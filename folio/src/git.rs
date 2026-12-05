//! Running git, as folio does: in a repo, its stdout stripped, its failure saying what git said.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// git `args` (in `repo`, if given), and its stripped stdout; its failure as folio says it: `git
/// ARGS: what git said`.
pub fn git(args: &[&str], repo: Option<&Path>) -> Result<String, String> {
    run(args, repo, None, true)
}

/// git `args` in `repo`, given `input` on stdin.
pub fn git_input(args: &[&str], repo: &Path, input: &str) -> Result<String, String> {
    run(args, Some(repo), Some(input), true)
}

/// Whether git `args` (in `repo`) succeeds; what it says is dropped.
pub fn succeeds(args: &[&str], repo: Option<&Path>) -> bool {
    let mut git = command(args, repo);
    if crate::interrupt::guard(&mut git).is_err() {
        return false;
    }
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

/// The disk size of the repo at `path`'s objects, packed and loose, as count-objects has it.
/// None if it isn't one.
pub fn disk_size(path: &Path) -> Option<u64> {
    if !path.join(".git").exists() {
        return None;
    }
    let counted = git(&["count-objects", "-v"], Some(path)).ok()?;
    let kib: u64 = counted
        .lines()
        .filter_map(|l| l.split_once(": "))
        .filter(|(k, _)| matches!(*k, "size" | "size-pack" | "size-garbage"))
        .filter_map(|(_, v)| v.trim().parse::<u64>().ok())
        .sum();
    Some(kib * 1024)
}

/// git `args` in `repo`, its stripped stdout; its failure as bottle's modules said it: what git
/// said, alone.
pub fn bottle_git(args: &[&str], repo: Option<&Path>) -> Result<String, String> {
    let mut git = command(args, repo);
    crate::interrupt::guard(&mut git)?;
    let line = crate::timing::line(std::iter::once(git.get_program()).chain(git.get_args()));
    let output = crate::timing::timed(|| line, || git.stdin(Stdio::null()).output())
        .map_err(|e| format!("git: {e}"))?;
    if !output.status.success() {
        crate::interrupt::check()?;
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

fn command(args: &[&str], repo: Option<&Path>) -> Command {
    let mut git = Command::new("git");
    if let Some(repo) = repo {
        git.arg("-C").arg(repo);
    }
    git.args(args);
    git
}

fn run(
    args: &[&str],
    repo: Option<&Path>,
    input: Option<&str>,
    check: bool,
) -> Result<String, String> {
    let mut git = command(args, repo);
    crate::interrupt::guard(&mut git)?;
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
    if check && !output.status.success() {
        crate::interrupt::check()?;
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
