//! A bottle's machine, once made: started (with its contract checked), commands run in it, and deleted.

use crate::runners::{self, Runner};

use bottle_formats::listing;

use crate::machines::Exec;
use crate::services::{self, HOST_ADDRESS, Network};
use crate::shell::quote as q;
use crate::specs::Spec;
use crate::task::Task;
use crate::{auth, builds, features, images};

use super::bind::binding;
use super::record::Made;
use super::record::{forget, save};
use super::state::Known;
use super::{Bottle, NETWORK, USER, get};

/// What bottle relies on inside every bottle, checked (as genie) whenever one starts. Documented in
/// bottle/features/base/install.sh; keep them in sync.
pub(super) const CONTRACT: [(&str, &str); 6] = [
    (
        "bottle-entrypoint is installed",
        "test -x /usr/local/bin/bottle-entrypoint",
    ),
    (
        "the genie user has UID 1000",
        "[ \"$(id -un)\" = genie ] && [ \"$(id -u)\" = 1000 ]",
    ),
    ("genie has passwordless sudo", "sudo -n true"),
    ("git is installed", "command -v git"),
    ("sshd is installed", "test -x /usr/sbin/sshd"),
    (
        "update-ca-certificates is installed",
        "test -x /usr/sbin/update-ca-certificates",
    ),
];

pub(super) fn sh(script: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script.into()]
}

/// Start the bottle's machine, bottle serve answering what it routes there as this bottle's, its
/// credentials read now. bottle-vm makes the machine's caching CA as it starts, for its policy's
/// hosts, and gives it to the bottle to trust (the base image's entrypoint does).
pub(super) fn start_machine(known: &Known, bottle: &Bottle) -> Result<(), String> {
    known.task().step("Telling bottle serve of it", || {
        known.serve.bind(binding(known.task(), bottle)?)
    })?;
    known.task().step("Starting its machine", || {
        runner_of(known.task(), bottle)?.start(bottle.machine())
    })?;
    if exec_setting_up(known.task(), bottle, &sh(TRUSTING), USER).is_err() {
        crate::task::say!(
            known.task(),
            "bottles",
            "bottle: {} doesn't trust its machine's CA yet, so HTTPS through its cache may fail \
             until it does",
            bottle.name
        );
    }
    Ok(())
}

/// Waits up to ten seconds for the bottle to trust its machine's CA, if it was given one. It does
/// once the system's bundle, which NODE_EXTRA_CA_CERTS also names, has the CA. The entrypoint adds
/// it as the machine starts, but nothing waits for the entrypoint. A program that reads the bundle
/// as it starts, such as Claude Code, would otherwise read the old one and refuse the new CA's
/// certificates. update-ca-certificates moves a complete new bundle into place, so a bundle that
/// has the CA is complete. The script fails if it waits the whole time.
const TRUSTING: &str = r#"# bottle trusts its CA
ca=/run/bottle/ca.crt bundle=/etc/ssl/certs/ca-certificates.crt
[ -f "$ca" ] || exit 0
cert=$(grep -v -- ----- "$ca" | tr -d '\n')
i=0
until tr -d '\n' < "$bundle" 2>/dev/null | grep -qF "$cert"; do
  i=$((i + 1))
  [ "$i" -lt 100 ] || exit 1
  sleep 0.1
done"#;

/// The policy the bottle's machine decides its connections by (services::network): what its
/// features cache, and what it routes to bottle serve: its services, ssh to bottles, and its
/// credentials' hosts, logged in or not.
pub(super) fn network(bottle: &Bottle) -> Result<Network, String> {
    let resolved = features::resolve(&bottle.features)?;
    Ok(services::network(
        &auth::credential_destinations(&bottle.features)?,
        images::cached_for(&resolved),
    ))
}

/// A machine's memory in MiB, from its spec's size (8G, 512M). It takes it as the guest touches it.
pub(super) fn memory_mib(memory: Option<&str>) -> Result<u64, String> {
    let given = memory.unwrap_or_default().trim().to_uppercase();
    let refused = || {
        format!(
            "a bottle needs its memory, a size in M or G, e.g. \"8G\" (not {})",
            memory.map_or("none".to_string(), crate::quoted)
        )
    };
    let (number, unit) = given.split_at(given.len().saturating_sub(1));
    if !(unit == "M" || unit == "G")
        || !number.starts_with(|c: char| ('1'..='9').contains(&c))
        || !number.chars().all(|c| c.is_ascii_digit())
    {
        return Err(refused());
    }
    let amount: u64 = number.parse().map_err(|_| refused())?;
    Ok(amount * if unit == "G" { 1024 } else { 1 })
}

/// Give the bottle the names of bottle serve's services, at the address whose flows its machine
/// routes there by name, and the name of each bottle it may ssh to, at its address.
pub(super) fn point_at_host(task: &Task, bottle: &Bottle) -> Result<(), String> {
    let mut entries: Vec<String> = services::NAMES
        .iter()
        .map(|name| format!("{HOST_ADDRESS} {name}"))
        .collect();
    entries.extend(
        bottle
            .ssh
            .iter()
            .map(|g| format!("{} {}", g.address, g.name)),
    );
    let script: Vec<String> = entries
        .iter()
        .map(|e| {
            format!(
                "grep -qsx {e} /etc/hosts || echo {e} >> /etc/hosts",
                e = q(e)
            )
        })
        .collect();
    exec_setting_up(task, bottle, &sh(&script.join("; ")), "root")
        .map(|_| ())
        .map_err(|e| {
            format!(
                "giving {} bottle serve's names failed: {e}",
                bottle.machine()
            )
        })
}

/// Point each of the bottle's repos' remotes where they are now (Mount::url): for one made when
/// they were elsewhere.
pub(super) fn point_remotes(task: &Task, bottle: &Bottle) -> Result<(), String> {
    let script: Vec<String> = bottle
        .mounts
        .iter()
        .flat_map(|m| {
            m.remotes.iter().map(move |r| {
                format!(
                    "git -C {} remote set-url {} {}",
                    q(&m.path),
                    q(&r.name),
                    q(&m.url(&r.name))
                )
            })
        })
        .collect();
    if script.is_empty() {
        return Ok(());
    }
    in_bottle(task, bottle, &sh(&script.join(" && ")))
        .map(|_| ())
        .map_err(|e| format!("pointing {}'s remotes failed: {e}", bottle.name))
}

/// Run a command in the bottle's running machine and return its output.
pub(super) fn exec(
    task: &Task,
    bottle: &Bottle,
    argv: &[String],
    user: Option<&str>,
    input: Option<&str>,
) -> Result<String, String> {
    runner_of(task, bottle)?.exec(bottle.machine(), argv, user, input)
}

/// As exec, for what sets the bottle up: at /, since its workdir is a checkout that's made only once
/// it's set up (init_mounts), and a command can't start in a directory that isn't there.
pub(super) fn exec_setting_up(
    task: &Task,
    bottle: &Bottle,
    argv: &[String],
    user: &str,
) -> Result<String, String> {
    runner_of(task, bottle)?.exec_at_root(bottle.machine(), argv, user)
}

pub(super) fn in_bottle(task: &Task, bottle: &Bottle, argv: &[String]) -> Result<String, String> {
    Ok(exec(task, bottle, argv, Some(USER), None)?
        .trim()
        .to_string())
}

pub fn start(known: &Known, name: &str) -> Result<Bottle, String> {
    known.warn_unset(name, &get(name)?.features)?;
    ensure_running(known, name)
}

/// A running bottle, bottle serve answering it: one on a runner is bound again, whatever bottle serve
/// has of it, since one that started while the runner was detached (a thread there taken over,
/// say) didn't bind it; one here, bottle serve binds as it starts, if it had stopped, unless
/// `bottle stop` had it let go of (its machine since started some other way).
fn rebind(known: &Known, bottle: &mut Bottle) -> Result<(), String> {
    if bottle.stopped {
        known.serve.bind(binding(known.task(), bottle)?)?;
        bottle.stopped = false;
        save(bottle, None)
    } else if bottle.runner == runners::LOCAL {
        known.serve.start().map(|_| ())
    } else {
        known.serve.bind(binding(known.task(), bottle)?)
    }
}

/// Start the bottle's machine if it isn't running, bottle serve answering it; one `known` running
/// isn't asked again.
pub fn ensure_running(known: &Known, name: &str) -> Result<Bottle, String> {
    let mut bottle = get(name)?;
    if known.running(name) {
        rebind(known, &mut bottle)?;
        return Ok(bottle);
    }
    if bottle.status != Made::Ready {
        return Err(format!(
            "{name} is {}; delete its thread to remove it (`bottle delete`)",
            bottle.status
        ));
    }
    let runner = runner_of(known.task(), &bottle)?;
    let Some(state) = runner.state(bottle.machine())? else {
        return Err(format!(
            "{}'s machine is gone; delete its thread (`bottle delete`)",
            bottle.name
        ));
    };
    if state != listing::State::Running {
        let given = bottle.network_version < NETWORK;
        if given {
            // Made with another policy than this one: given it now.
            runner.configure(bottle.machine(), &network(&bottle)?)?;
            bottle.network_version = NETWORK;
            save(&bottle, None)?;
        }
        start_machine(known, &bottle)?;
        crate::log::log!("bottles", "{}: started", bottle.name);
        if bottle.stopped {
            bottle.stopped = false;
            save(&bottle, None)?;
        }
        if given {
            // What's set up in it for its policy, again; one made with this policy has all it needs
            // on its disk, as bottle-vm's start alone would find it.
            verify_contract(known.task(), &bottle)?;
            point_at_host(known.task(), &bottle)?;
            point_remotes(known.task(), &bottle)?;
        }
    } else {
        rebind(known, &mut bottle)?;
    }
    known.started(name);
    Ok(bottle)
}

/// Where a bottle on `runner` is, as it's said of its spec.
pub(super) fn place(runner: &str) -> String {
    if runner == runners::LOCAL {
        "this machine".to_string()
    } else {
        format!("runner {runner}")
    }
}

/// Give the stopped bottle what `spec` says of what a machine can be given once it's made: its memory,
/// and whether it runs VMs of its own. The rest of its spec is its image's, or its disk's, and stays.
pub fn refit(known: &Known, name: &str, spec: &Spec) -> Result<(), String> {
    let mut bottle = get(name)?;
    let same = |b: &Bottle| b.spec.memory == spec.memory && b.spec.nested == spec.nested;
    if same(&bottle) {
        return Ok(());
    }
    let runner = runner_of(known.task(), &bottle)?;
    if runner.state(bottle.machine())? == Some(listing::State::Running) {
        return Ok(());
    }
    let wanted = Spec {
        memory: spec.memory.clone(),
        nested: spec.nested,
        ..bottle.spec.clone()
    };
    let wanted = wanted.canonical(Some(runner.memory_mib()?), &place(&bottle.runner))?;
    runner.resize(
        bottle.machine(),
        memory_mib(Some(&wanted.memory))?,
        wanted.nested,
    )?;
    bottle.spec = wanted;
    save(&bottle, None)?;
    crate::log::log!(
        "bottles",
        "{name}: has {} of memory now{}",
        bottle.spec.memory,
        if bottle.spec.nested {
            ", and nested virtualization"
        } else {
            ""
        }
    );
    Ok(())
}

/// Stop the bottle's machine, its disk kept, and have bottle serve let go of it until it's started
/// (Bottle::stopped). One stopped already is let go of all the same.
pub fn stop(known: &Known, name: &str) -> Result<(), String> {
    let mut bottle = get(name)?;
    let runner = runner_of(known.task(), &bottle)?;
    bottle.stopped = true;
    save(&bottle, None)?;
    known.forget(name);
    let running =
        || Ok::<_, String>(runner.state(bottle.machine())? == Some(listing::State::Running));
    let stopped = known.serve.release(name).and_then(|()| {
        if !running()? {
            return Ok(());
        }
        match runner.stop(bottle.machine()) {
            // One that had to be killed is said to have failed, and is stopped.
            Err(e) if running()? => Err(e),
            _ => Ok(()),
        }
    });
    if let Err(e) = stopped {
        // It runs on, answered as before.
        bottle.stopped = false;
        save(&bottle, None)?;
        known.serve.bind(binding(known.task(), &bottle)?)?;
        return Err(format!("couldn't stop {name}: {e}"));
    }
    crate::log::log!("bottles", "{name}: stopped");
    Ok(())
}

/// Fail loudly unless the running bottle provides everything bottle relies on (CONTRACT).
pub(super) fn verify_contract(task: &Task, bottle: &Bottle) -> Result<(), String> {
    let checks: Vec<String> = CONTRACT
        .iter()
        .map(|(what, test)| format!("sh -c {} >/dev/null 2>&1 || echo {}", q(test), q(what)))
        .collect();
    let missing = exec_setting_up(
        task,
        bottle,
        &sh(&format!("# bottle contract\n{}", checks.join("\n"))),
        USER,
    )
    .map(|said| said.trim().to_string())
    .unwrap_or_else(|e| format!("couldn't run the checks as {USER} ({e})"));
    if !missing.is_empty() {
        let problems: Vec<&str> = missing.lines().collect();
        return Err(format!(
            "{} doesn't meet the bottle contract: {}",
            bottle.environment(),
            problems.join("; ")
        ));
    }
    Ok(())
}

/// The command line, for this machine, that runs `argv` in the bottle as genie, at its first mount:
/// started if it's stopped, logged in first to what its features need.
pub fn exec_command(
    known: &Known,
    name: &str,
    argv: &[String],
    tty: bool,
) -> Result<std::process::Command, String> {
    known.warn_unset(name, &get(name)?.features)?;
    let bottle = ensure_running(known, name)?;
    let how = Exec {
        user: Some(USER),
        workdir: Some(bottle.workdir()),
        tty,
        ..Default::default()
    };
    runner_of(known.task(), &bottle)?.exec_command(bottle.machine(), argv, &how)
}

/// Remove every part of the bottle that exists, then its record, and any images gone stale.
///
/// Each step tolerates its part being absent, so this also finishes off a bottle left half-made or
/// half-deleted. If a step fails, the record stays (marked broken) so the next delete can retry.
pub fn delete(known: &Known, name: &str) -> Result<(), String> {
    known.forget(name);
    let mut bottle = get(name)?;
    // The registry says the machine is the bottle's: a machine has no labels to ask.
    let runner = runner_of(known.task(), &bottle)?;
    let mut failures = Vec::new();
    if let Err(e) = known.serve.release(&bottle.name) {
        failures.push(format!("egress: {e}"));
    }
    if let Err(e) = runner.delete(bottle.machine()) {
        failures.push(format!("machine: {e}"));
    }
    if !failures.is_empty() {
        crate::task::say!(
            known.task(),
            "bottles",
            "{name}: deleting left parts behind: {}",
            failures.join("; ")
        );
        bottle.status = Made::Broken;
        save(&bottle, None)?;
        return Err(format!(
            "couldn't fully delete {name} ({}); try again, and what's left is deleted",
            failures.join("; ")
        ));
    }
    forget(name);
    crate::log::log!("bottles", "{name}: deleted");
    // Images no machine is on, and no bottle made now would be.
    builds::sweep(&runner);
    Ok(())
}

/// Leave the bottle where it is, as bottle's no longer: bottle serve no longer answers it, and its
/// record's gone, so nothing starts it or binds it again; its record, to put back (readopt) or to
/// delete its machine by. For a bottle on a runner that's off, whose thread is taken over.
pub fn abandon(known: &Known, name: &str) -> Result<Bottle, String> {
    known.forget(name);
    let bottle = get(name)?;
    known.serve.release(&bottle.name)?;
    forget(name);
    crate::log::log!("bottles", "{name}: abandoned, on {}", bottle.runner);
    Ok(bottle)
}

/// A bottle abandoned, bottle's again, its record in thread directory `owner`.
pub fn readopt(known: &Known, bottle: &Bottle, owner: &std::path::Path) -> Result<(), String> {
    known.forget(&bottle.name);
    save(bottle, Some(owner))?;
    crate::log::log!("bottles", "{}: readopted", bottle.name);
    Ok(())
}

pub fn runner_of(task: &Task, bottle: &Bottle) -> Result<Runner, String> {
    runners::get(task, &bottle.runner)
}
