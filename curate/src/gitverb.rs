//! The `git` verb: run a git command as if you were in write mode.
//!
//! In read mode HEAD is the clean line, where half of git is beside the point. The clean line has
//! no upstream to pull from, its log isn't the branch's, and `git status` is the review rather
//! than a report on your work. So catching up with the working line is `curate write`, the
//! command, `curate read`: three commands to run one, and the two on the outside are bookkeeping.
//!
//! This is those three as one. It borrows write mode for exactly as long as the command takes,
//! and puts the review back afterwards however the command went: failure, a signal, a pager you
//! quit out of. The review comes back because the approved set is content, and running git on the
//! working line doesn't change what you already read.

use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::base::{left_behind, left_behind_note};
use crate::error::{Refused, Result};
use crate::gitcmd::HOOK_GUARD;
use crate::modes::switch_mode;
use crate::state::{Mode, Repo, Session, named, short};
use crate::timing;

/// Hand the command to git, with curate's stdio, and say how it went.
///
/// Not `Git`, which captures output and is for git curate reads. This one is the user's own
/// command. It gets the terminal, so a pager pages, `add -p` prompts, and a colour is still a
/// colour.
fn run_git(repo: &Repo, args: &[String]) -> i32 {
    let mut command = repo.runner.command();
    command.args(args);
    // The runner guards against re-entering curate's own hooks, which is right for the git
    // curate runs and wrong here. This is your git, and in write mode curate's hooks have things
    // to tell you: `curate git switch elsewhere` is exactly when post-checkout should speak up.
    command.env_remove(HOOK_GUARD);
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    let argv = std::iter::once("git".to_string())
        .chain(args.iter().cloned())
        .collect();
    let status = timing::timed(argv, || command.status());
    match status {
        // A signal is reported as shells report it, 128 + n.
        Ok(status) => status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        Err(error) => {
            eprintln!("curate: couldn't run git: {error}");
            1
        }
    }
}

/// Back to read mode, unless the command moved HEAD out from under the review.
///
/// A checkout inside the borrowed write mode is legal and sometimes the point, but it means the
/// working line is no longer where you're standing, so there's no review to return to. Say so
/// rather than fail the switch.
fn restore(repo: &Repo, session: &Session) -> Result<()> {
    if repo.on(&session.working) {
        switch_mode(repo, Mode::Read)?;
        return Ok(());
    }
    eprintln!(
        "curate: HEAD is {} now, not {}, so there was no\n        review to come back to. Your command ran, \
         and your approvals are safe in\n        {}.\nTo get back:  git switch {} && curate read",
        repo.here(),
        named(&session.working),
        session.reference(),
        short(&session.working)
    );
    Ok(())
}

/// A Ctrl-C, from when this is made until it's dropped, is curate's to outlive: git's to act on,
/// while git runs, and never the end of curate, so that it can put the review back. A handler
/// rather than ignoring it, since git inherits an ignored signal but not a handler.
struct Outlived {
    interrupted: Arc<AtomicBool>,
    handler: Option<signal_hook::SigId>,
}

impl Outlived {
    fn new() -> Outlived {
        let interrupted = Arc::new(AtomicBool::new(false));
        let handler =
            signal_hook::flag::register(signal_hook::consts::SIGINT, interrupted.clone()).ok();
        Outlived {
            interrupted,
            handler,
        }
    }

    /// Whether a Ctrl-C has come.
    fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::Relaxed)
    }
}

impl Drop for Outlived {
    fn drop(&mut self) {
        if let Some(handler) = self.handler {
            signal_hook::low_level::unregister(handler);
        }
    }
}

/// How a shell reports a command a Ctrl-C ended.
const INTERRUPTED: i32 = 128 + 2;

pub fn git(repo: &Repo, args: &[String]) -> Result<i32> {
    if args.is_empty() {
        return Err(Refused("usage: curate git <command> [args...]".into()));
    }
    // From before write mode is borrowed until the review is back, not only while git runs: a
    // Ctrl-C in between would otherwise leave the review in write mode.
    let outlived = Outlived::new();
    let session = repo.session();
    let Some(session) = session.filter(|_| repo.mode() == Mode::Read) else {
        // Already an ordinary repository, write mode or no review at all, so `curate git x` is
        // `git x`. The point of it working here too is that you never have to know which mode
        // you were in to type it.
        return Ok(run_git(repo, args));
    };
    switch_mode(repo, Mode::Write)?;
    // A Ctrl-C before git started was meant for it, and stops it before it does.
    let code = if outlived.interrupted() {
        INTERRUPTED
    } else {
        run_git(repo, args)
    };
    // However it went, Ctrl-C included: leaving you on the clean line with the working line's
    // index would be the one state curate exists to prevent.
    restore(repo, &session)?;
    // A pull, or bottle bringing an agent's push along, may have rewritten the working line past
    // its base. Not asked here: the command was git's, and whoever ran it may not be you.
    if left_behind(repo, &session) {
        eprintln!("curate: {}", left_behind_note(&session));
    }
    Ok(code)
}
