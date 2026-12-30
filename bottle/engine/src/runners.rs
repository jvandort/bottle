//! Runners: the machines bottles run on (`bottle runner`, runner.rs), as bottles use them.
//!
//! This machine is `local`; another is a Linux machine reached over ssh, whose bottle-runner (`on
//! RUNNER`: the runner's cli) has its machines, by their own names, and its disks and CAs. Images
//! are built there, as asked from here (builds.rs), and are disks it keeps. A machine mounts a repo's objects from
//! the repo itself here, and on a runner from a bare mirror of it there, pushed into over this
//! program's ssh as the machine is made.
//!
//! What a machine routes to bottle serve goes to its sockets here (services.rs); on a runner, to
//! sockets there, under its user's home (services_sockets), which bottle serve forwards here, over
//! its shared connection, while it answers bottles there (forwards), to sockets of
//! that runner's own. Those there are named for this machine (controller_key), so two machines
//! bottle runs on can share a runner.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use bottle_formats::listing::{Info, State};
use sha2::{Digest, Sha256};

use crate::machines::{self, Cli, Create, Exec, Mount};
use crate::repos::{self, Repo};
use crate::services::Network;
use crate::shell::quote as shell_quote;
use crate::task::Task;
use crate::{daemon, services};

pub use crate::machines::LOCAL;
/// Where on a runner, under its user's home, bottle keeps bare mirrors of the repos its machines
/// mount objects from.
const MIRRORS: &str = ".bottle/git";
/// Where on a runner, under its user's home, the sockets bottle serve's are forwarded to are, a
/// directory for each machine bottle runs on (controller_key).
const SERVICES: &str = ".bottle/services";
/// How long a list waits for a runner to answer at all, in seconds: one that's off (turned off,
/// but not detached) doesn't refuse, it says nothing, so each one asked costs this.
pub const LIST_TIMEOUT: u32 = 3;

/// Runner `name`: its machines, by their names there, and the bottle-runner that has them (cli).
#[derive(Debug)]
pub struct Runner {
    pub name: String,
    pub cli: Cli,
    info: OnceCell<Info>,
}

impl Runner {
    fn new(name: &str, task: &Task) -> Runner {
        Runner {
            name: name.into(),
            cli: Cli::on(name, task),
            info: OnceCell::new(),
        }
    }

    /// The operation it's for.
    pub fn task(&self) -> &Task {
        &self.cli.task
    }

    fn host(&self) -> Result<&Info, String> {
        if let Some(info) = self.info.get() {
            return Ok(info);
        }
        let info = machines::info(&self.cli)?;
        Ok(self.info.get_or_init(|| info))
    }

    /// How much memory it has, in MiB: what a bottle's spec there must fit.
    pub fn memory_mib(&self) -> Result<u64, String> {
        if self.name == LOCAL {
            return crate::specs::host_memory_mib();
        }
        Ok(self.host()?.memory_mib)
    }

    /// How many mounts and disks a machine on it has room for, its image's disks and its own root
    /// among them.
    pub fn room(&self) -> Result<usize, String> {
        Ok(self.host()?.room)
    }

    /// Where a machine on it reaches bottle serve's services, by service: bottle serve's sockets,
    /// here; on a runner, sockets there that bottle serve forwards here (forwards).
    pub fn services_sockets(&self) -> Result<BTreeMap<String, String>, String> {
        let here = daemon::services_sockets();
        if self.name == LOCAL {
            return Ok(here
                .into_iter()
                .map(|(k, v)| (k, v.display().to_string()))
                .collect());
        }
        let there = format!(
            "{}/{SERVICES}/{}",
            home(self.task(), &self.name)?,
            controller_key()
        );
        Ok(here
            .into_keys()
            .map(|name| (name.clone(), format!("{there}/{name}.sock")))
            .collect())
    }

    /// What bottle serve forwards to a runner while it answers bottles there, as forward_until
    /// takes it: each of its services' sockets there, =, its own.
    pub fn forwards(&self) -> Result<Vec<String>, String> {
        let here = daemon::services_sockets();
        Ok(self
            .services_sockets()?
            .into_iter()
            .map(|(name, there)| format!("{there}={}", here[&name].display()))
            .collect())
    }

    /// Where on it a machine mounts `repo`'s objects from: the repo's own here, so nothing is
    /// copied; on a runner, a bare mirror of it there, brought up to date by a push from here.
    /// Fetches aren't served from the mirror: they come here, as everything routed does.
    pub fn objects(&self, repo: &Repo) -> Result<PathBuf, String> {
        if self.name == LOCAL {
            return repos::objects_dir(repo);
        }
        let git_dir = repos::objects_dir(repo)?.parent().unwrap().to_path_buf();
        let ssh = [
            crate::me(),
            "runner".into(),
            "ssh".into(),
            self.name.clone(),
        ];
        let there = format!(
            "{}/{MIRRORS}/{}.git",
            home(self.task(), &self.name)?,
            mirror_key(&git_dir)
        );
        let mut made = Command::new(&ssh[0]);
        self.task().guard(&mut made)?;
        let made = made
            .args(&ssh[1..])
            .arg(format!(
                "[ -d {q} ] || git init -q --bare {q}",
                q = shell_quote(&there)
            ))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if !made.status.success() {
            self.task().check()?;
            return Err(format!(
                "runner {}: {}",
                self.name,
                machines::error_of(&String::from_utf8_lossy(&made.stderr))
            ));
        }
        // git runs this program's ssh, a "simple" one to it: the runner's name for a host, and
        // git's command.
        let ssh_command = ssh[..3]
            .iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        let mut pushed = Command::new("git");
        self.task().guard(&mut pushed)?;
        let pushed = pushed
            .arg("-C")
            .arg(&git_dir)
            .args([
                "push",
                "--quiet",
                "--mirror",
                &format!("{}:{there}", self.name),
            ])
            .env("GIT_SSH_COMMAND", ssh_command)
            .env("GIT_SSH_VARIANT", "simple")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if !pushed.status.success() {
            self.task().check()?;
            return Err(format!(
                "runner {}: copying {} there failed: {}",
                self.name,
                repo.name,
                String::from_utf8_lossy(&pushed.stderr).trim()
            ));
        }
        Ok(PathBuf::from(there).join("objects"))
    }

    // Its machines, as machines.rs has them, by their names there.

    /// A stopped machine. Its policy's routes to bottle serve's services are to where they are on the
    /// runner (services_sockets).
    pub fn create(&self, machine: Create, network: &Network) -> Result<(), String> {
        let policy = services::with_sockets(network, &self.services_sockets()?)?;
        machines::create(&machine, &policy, &self.cli)
    }

    pub fn configure(&self, machine: &str, network: &Network) -> Result<(), String> {
        let policy = services::with_sockets(network, &self.services_sockets()?)?;
        machines::configure(machine, &policy, &self.cli)
    }

    pub fn resize(&self, machine: &str, memory_mib: u64, nested: bool) -> Result<(), String> {
        machines::resize(machine, memory_mib, nested, &self.cli)
    }

    pub fn start(&self, machine: &str) -> Result<(), String> {
        machines::start(machine, &self.cli)
    }

    pub fn stop(&self, machine: &str) -> Result<(), String> {
        machines::stop(machine, &self.cli)
    }

    pub fn delete(&self, machine: &str) -> Result<(), String> {
        machines::delete(machine, &self.cli)
    }

    pub fn state(&self, machine: &str) -> Result<Option<State>, String> {
        machines::state(machine, &self.cli)
    }

    /// Every machine there, by name: its state. A runner is given LIST_TIMEOUT seconds to answer,
    /// not the usual: a list doesn't wait long for one that's off.
    pub fn states(&self) -> Result<BTreeMap<String, State>, String> {
        machines::states(&self.briefly())
    }

    /// How it's asked for a list: given LIST_TIMEOUT seconds to answer.
    fn briefly(&self) -> Cli {
        self.cli.within(LIST_TIMEOUT)
    }

    pub fn exec(
        &self,
        machine: &str,
        argv: &[String],
        user: Option<&str>,
        input: Option<&str>,
    ) -> Result<String, String> {
        let how = Exec {
            user,
            ..Default::default()
        };
        machines::exec(machine, argv, &how, input, &self.cli)
    }

    /// As exec, at / rather than where the machine's commands run, which may not be there yet.
    pub fn exec_at_root(
        &self,
        machine: &str,
        argv: &[String],
        user: &str,
    ) -> Result<String, String> {
        let how = Exec {
            user: Some(user),
            workdir: Some("/"),
            ..Default::default()
        };
        machines::exec(machine, argv, &how, None, &self.cli)
    }

    pub fn exec_command(
        &self,
        machine: &str,
        argv: &[String],
        how: &Exec,
    ) -> Result<std::process::Command, String> {
        machines::exec_command(machine, argv, how, &self.cli)
    }

    /// Its disks, by name; asked briefly, as states is.
    pub fn disks(&self) -> Result<BTreeMap<String, bottle_formats::listing::Disk>, String> {
        machines::disks(&self.briefly())
    }

    pub fn create_disk(&self, name: &str, gib: u64) -> Result<(), String> {
        machines::create_disk(name, gib, None, &self.cli)
    }

    pub fn grow_disk(&self, name: &str, gib: u64) -> Result<(), String> {
        machines::grow_disk(name, gib, &self.cli)
    }

    pub fn remove_disk(&self, name: &str) -> Result<(), String> {
        machines::remove_disk(name, &self.cli)
    }

    /// Copies its disk `name` to runner `to`, which then has it too.
    pub fn copy_disk(&self, name: &str, to: &Runner) -> Result<(), String> {
        machines::copy_disk(name, &self.cli, &to.cli)
    }

    /// Whether it's off: detached, or not answering, as `ls` asks it (which any bottle-runner
    /// answers, an older one too). This machine never is.
    pub fn is_off(&self) -> bool {
        if self.name == LOCAL {
            return false;
        }
        registered().is_ok_and(|r| r.get(&self.name).copied().unwrap_or(false))
            || self.states().is_err()
    }

    pub fn mount(&self, repo: &Repo, target: &str) -> Result<Mount, String> {
        Ok(Mount {
            source: self.objects(repo)?,
            target: target.into(),
        })
    }
}

/// A repo's name among a runner's mirrors: its name, and a hash of where it is here.
pub fn mirror_key(git_dir: &std::path::Path) -> String {
    let base = if git_dir.file_name().is_some_and(|n| n == ".git") {
        git_dir.parent().and_then(|p| p.file_name())
    } else {
        git_dir.file_name()
    };
    let name = base.unwrap_or_default().to_string_lossy();
    let name = name.strip_suffix(".git").unwrap_or(&name).to_string();
    let hash: String = Sha256::digest(git_dir.as_os_str().as_encoded_bytes())[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{name}-{hash}")
}

/// Every remote runner added (`bottle runner add`), by name: whether it's detached.
pub fn registered() -> Result<BTreeMap<String, bool>, String> {
    crate::runner::detached().map_err(|e| e.to_string())
}

/// Runner `name`'s user's home there, as runner.rs keeps it (asking the runner once).
pub fn home(task: &Task, name: &str) -> Result<String, String> {
    crate::runner::home(task, name).map_err(|e| e.to_string())
}

/// This machine, bottle's home on it, among those bottle runs on: what its sockets on a runner are
/// named for.
pub fn controller_key() -> String {
    let uname = rustix::system::uname();
    let host = uname.nodename().to_string_lossy();
    let key = format!("{host}\0{}", crate::home().display());
    Sha256::digest(key.as_bytes())[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The runner named `name`: this machine, or one added with `bottle runner add`. What's asked of it is
/// for `task`.
pub fn get(task: &Task, name: &str) -> Result<Runner, String> {
    if name != LOCAL && !registered()?.contains_key(name) {
        return Err(format!(
            "no runner named {}; add one with `bottle runner add {name} --ssh DESTINATION`",
            crate::quoted(name)
        ));
    }
    Ok(Runner::new(name, task))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    #[test]
    fn a_runners_machines_are_its_own_by_their_names_there_routed_to_sockets_forwarded_here() {
        let env = tempdir::isolated();
        std::fs::write(
            env.home().join("runners.json"),
            r#"{"version": 1, "runners": {"box": {"ssh": "box", "home": "/home/me"}}}"#,
        )
        .unwrap();
        let task = crate::task::tests::unwatched();
        let boxed = get(&task, "box").unwrap();
        assert!(boxed.cli.is(&Cli::on("box", &task)));
        let key = controller_key();
        let there = boxed.services_sockets().unwrap();
        let here = daemon::services_sockets();
        assert_eq!(
            there["git"],
            format!("/home/me/.bottle/services/{key}/git.sock")
        );
        assert_eq!(
            there.keys().collect::<Vec<_>>(),
            here.keys().collect::<Vec<_>>()
        );
        let forwards = boxed.forwards().unwrap();
        assert!(
            forwards.contains(&format!(
                "/home/me/.bottle/services/{key}/ssh.sock={}",
                here["ssh"].display()
            )),
            "{forwards:?}"
        );
    }

    #[test]
    fn a_repos_mirror_on_a_runner_is_named_for_it_and_where_it_is() {
        let key = mirror_key(std::path::Path::new("/src/app/.git"));
        assert!(
            key.starts_with("app-") && key.len() == "app-".len() + 8,
            "{key}"
        );
        assert!(mirror_key(std::path::Path::new("/src/bare.git")).starts_with("bare-"));
        assert_ne!(key, mirror_key(std::path::Path::new("/elsewhere/app/.git")));
    }
}
