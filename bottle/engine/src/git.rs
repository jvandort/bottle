//! Running git, as bottle does: in a repo, its stdout stripped, its failure saying what git said.
//!
//! Nearly all of it is over in milliseconds, so it's run for no Task (task.rs): there's nothing to tell
//! of or to stop. What's part of an undoing is (`of`), or a Ctrl-C would end it halfway. One that a
//! Ctrl-C ended, as the terminal sends it to git too, is "interrupted".

use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use crate::task::Task;

/// git, as a Task has it run.
#[derive(Clone, Copy)]
pub struct Git<'a>(Option<&'a Task>);

/// git for `task`: refused once that's cancelled, and in an undoing out of a Ctrl-C's reach.
pub fn of(task: &Task) -> Git<'_> {
    Git(Some(task))
}

/// git for none, which nothing refuses, and a Ctrl-C reaches.
pub const ANY: Git<'static> = Git(None);

impl Git<'_> {
    /// As `git`.
    pub fn git(self, args: &[&str], repo: Option<&Path>) -> Result<String, String> {
        run(self, args, repo, None)
    }

    /// As `git_input`.
    pub fn input(self, args: &[&str], repo: &Path, input: &str) -> Result<String, String> {
        run(self, args, Some(repo), Some(input))
    }

    fn guard(self, command: &mut Command) -> Result<(), String> {
        self.0.map_or(Ok(()), |task| task.guard(command))
    }
}

/// git `args` (in `repo`, if given), and its stripped stdout; its failure as bottle says it: `git
/// ARGS: what git said`.
pub fn git(args: &[&str], repo: Option<&Path>) -> Result<String, String> {
    ANY.git(args, repo)
}

/// git `args` in `repo`, given `input` on stdin.
pub fn git_input(args: &[&str], repo: &Path, input: &str) -> Result<String, String> {
    ANY.input(args, repo, input)
}

/// Each of `settings` (a key, its value) made the one value its key has in `repo`'s own config. What's
/// there is read first, all of it at once, and only what's otherwise is written: nearly always
/// nothing, where a git for each took longer than all the rest of starting a thread that's running.
pub fn configure(repo: &Path, settings: &[(String, String)]) -> Result<(), String> {
    // Unreadable, it's written: git then says what's wrong.
    let there = git(&["config", "--local", "--null", "--list"], Some(repo)).unwrap_or_default();
    for (key, value) in settings {
        let listed = as_listed(key);
        let mut values = there
            .split('\0')
            .filter_map(|entry| entry.split_once('\n'))
            .filter_map(|(k, v)| (k == listed).then_some(v));
        if values.next() != Some(value.as_str()) || values.next().is_some() {
            git(&["config", "--replace-all", key, value], Some(repo))?;
        }
    }
    Ok(())
}

/// A config key as git lists it: its section and its name in lower case, what's between as it is.
fn as_listed(key: &str) -> String {
    let (section, rest) = key.split_once('.').unwrap_or((key, ""));
    let (between, name) = rest.rsplit_once('.').unwrap_or(("", rest));
    let dot = if between.is_empty() { "" } else { "." };
    format!(
        "{}.{between}{dot}{}",
        section.to_lowercase(),
        name.to_lowercase()
    )
}

/// Whether git `args` (in `repo`) succeeds; what it says is dropped.
pub fn succeeds(args: &[&str], repo: Option<&Path>) -> bool {
    let mut git = command(args, repo);
    let line = crate::timing::line(std::iter::once(git.get_program()).chain(git.get_args()));
    crate::timing::timed(
        || line,
        || {
            git.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        },
    )
}

/// git `args` in `repo`, its stripped stdout; its failure as bottle's modules said it: what git
/// said, alone.
pub fn bottle_git(args: &[&str], repo: Option<&Path>) -> Result<String, String> {
    let mut git = command(args, repo);
    let line = crate::timing::line(std::iter::once(git.get_program()).chain(git.get_args()));
    let output = crate::timing::timed(|| line, || git.stdin(Stdio::null()).output())
        .map_err(|e| format!("git: {e}"))?;
    if !output.status.success() {
        interrupted(output.status)?;
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if said.is_empty() {
            let mut line = vec!["git".to_string()];
            if let Some(repo) = repo {
                line.extend(["-C".to_string(), repo.display().to_string()]);
            }
            line.extend(args.iter().map(|a| a.to_string()));
            format!("{} failed", line.join(" "))
        } else {
            said
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Refused, if what exited with `status` was ended by a Ctrl-C.
fn interrupted(status: ExitStatus) -> Result<(), String> {
    if status.signal() == Some(signal_hook::consts::SIGINT) {
        return Err(crate::task::INTERRUPTED.into());
    }
    Ok(())
}

fn command(args: &[&str], repo: Option<&Path>) -> Command {
    let mut git = Command::new("git");
    if let Some(repo) = repo {
        git.arg("-C").arg(repo);
    }
    git.args(args);
    git
}

fn run(
    this: Git,
    args: &[&str],
    repo: Option<&Path>,
    input: Option<&str>,
) -> Result<String, String> {
    let mut git = command(args, repo);
    this.guard(&mut git)?;
    let mut child = git
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if let Some(input) = input {
        // What git doesn't read is its to refuse: a failure here shows in its status.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    }
    let output = crate::timing::timed(
        || {
            let mut line = vec!["git"];
            if let Some(repo) = repo {
                line.extend(["-C", repo.to_str().unwrap_or("?")]);
            }
            line.extend(args);
            crate::timing::line(line.into_iter().map(std::ffi::OsStr::new))
        },
        || child.wait_with_output(),
    )
    .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !output.status.success() {
        interrupted(output.status)?;
        let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let why = if said.is_empty() {
            format!("exit {}", output.status.code().unwrap_or(-1))
        } else {
            said
        };
        return Err(format!("git {}: {why}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir;

    #[test]
    fn configure_writes_only_whats_otherwise() {
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let repo = tempdir::repo(&tmp.path().join("r"));
        let settings = [
            ("remote.bottle/A.b.url", "/some where"),
            ("remote.bottle/A.b.curateDelete", "true"),
            ("branch.main.remote", "bottle"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let all = |key: &str| git(&["config", "--local", "--get-all", key], Some(&repo)).unwrap();
        let file = repo.join(".git/config");
        configure(&repo, &settings).unwrap();
        for (key, value) in &settings {
            assert_eq!(&all(key), value);
        }
        // As it is, it isn't written: git replaces the file when it writes.
        let inode = |p: &Path| std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(p).unwrap());
        let held = std::fs::File::open(&file).unwrap(); // so its inode isn't used again
        let before = inode(&file);
        configure(&repo, &settings).unwrap();
        assert_eq!(inode(&file), before);
        drop(held);
        // Edited, or added to, it's repaired.
        git(
            &["config", "remote.bottle/A.b.url", "elsewhere"],
            Some(&repo),
        )
        .unwrap();
        git(
            &["config", "--add", "branch.main.remote", "bottle"],
            Some(&repo),
        )
        .unwrap();
        configure(&repo, &settings).unwrap();
        for (key, value) in &settings {
            assert_eq!(&all(key), value);
        }
        assert!(configure(tmp.path(), &settings).is_err());
    }
}
