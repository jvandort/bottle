//! `bottle hook`: what git runs for a push, in place of the repo's own hooks (git_hooks.rs). What git
//! says of the push is read here, and pushes.rs decides and does the rest. What's said reaches whoever
//! pushed, as `remote:` lines in the push's output.
//!
//!     bottle hook pre-receive|post-receive   (a bottle's push, which bottle serve has git take)
//!     bottle hook lane-pre-receive           (the user's push to a thread's lane remote)
//!
//! Git gives each what the push updates on stdin, `<old> <new> <ref>` a line, and the rest in the
//! environment: the namespace pushed into, and the objects pushed while they're in quarantine. A
//! pre-receive that fails refuses the push, whole.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

use bottle_engine::pushes::{self, Update};

const USAGE: &str = "hook pre-receive|post-receive|lane-pre-receive";

pub fn main(mut args: impl Iterator<Item = String>) -> ExitCode {
    let accepted = match (args.next().as_deref(), args.next()) {
        (Some("pre-receive"), None) => pre_receive(),
        (Some("post-receive"), None) => {
            post_receive();
            true
        }
        (Some("lane-pre-receive"), None) => lane_pre_receive(),
        _ => return crate::usage_error(USAGE),
    };
    match accepted {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}

/// What the push updates.
fn updates() -> Vec<Update> {
    let lines = io::stdin().lock().lines().map_while(Result::ok);
    lines.filter_map(|line| Update::parse(&line)).collect()
}

fn namespace() -> String {
    std::env::var("GIT_NAMESPACE").unwrap_or_default()
}

/// Whether the push is taken.
fn pre_receive() -> bool {
    let refused = pushes::refusals(&namespace(), &updates());
    for why in &refused {
        eprintln!("bottle: {why}");
    }
    refused.is_empty()
}

/// What's said goes to $BOTTLE_GIT_HOOK_LOG too, for bottle serve's log.
fn post_receive() {
    let git_dir = std::env::var_os("GIT_DIR").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let git_dir = fs::canonicalize(&git_dir).unwrap_or(git_dir);
    let said = pushes::received(&git_dir, &namespace(), &updates());
    for line in &said {
        println!("bottle: {line}");
    }
    if let Some(log) = std::env::var_os("BOTTLE_GIT_HOOK_LOG")
        && !said.is_empty()
        && let Ok(mut file) = OpenOptions::new().append(true).create(true).open(log)
    {
        let lines: String = said.iter().map(|s| format!("{s}\n")).collect();
        let _ = file.write_all(lines.as_bytes());
    }
}

/// Whether the push is taken. The -c settings the remote's receive-pack runs with (lanes.rs) say which
/// remote and lane it's to: bottle.remote and bottle.out.
fn lane_pre_receive() -> bool {
    let setting = |key: &str| -> Option<String> {
        let mut git = Command::new("git");
        let out = git.args(["config", key]).stderr(Stdio::null()).output();
        let out = out.ok().filter(|out| out.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let (Some(remote), Some(out)) = (setting("bottle.remote"), setting("bottle.out")) else {
        return false;
    };
    let mut taken = true;
    for deleted in pushes::delete_from_lane(&remote, &out, &updates()) {
        match deleted {
            Ok(said) => println!("bottle: {said}"),
            Err(kept) => {
                println!("bottle: {kept}");
                taken = false;
            }
        }
    }
    taken
}
