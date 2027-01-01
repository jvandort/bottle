//! Threads: one line of work in one repo, and the bottle it's being worked in.
//!
//! A thread has a kebab-case name, unique within its repo; its bottle is named `<repo
//! key>-<thread>`, unique across repos. Its record is in its slot (see store.rs), and its state is
//! read live from bottle, never trusted from the record:
//!
//! ```text
//! running   the bottle is up: attach to it
//! stopped   the VM stopped, its disk intact (`bottle stop`, a crash, a restart): start it, and the
//!           work is all there
//! paused    no bottle, and a snapshot of it (see snapshots.rs): attaching resumes it in a new
//!           bottle, made from the repo's spec as it is now
//! missing   no bottle, and no snapshot: only what's in the lane is left. A thread that has had a
//!           snapshot is never so; one that hasn't is, when its bottle is deleted from under it.
//! ```
//!
//! A thread keeps its latest snapshot, bottle or not: a resume restores it and leaves it, and only
//! the next snapshot, made whole, takes its place (store.rs's slots). With a bottle, it's what the
//! thread was when it was taken, and the bottle has what's happened since.
//!
//! A thread can be archived (archive.rs), paused or missing: kept as it is, but out of reach by name
//! until it's unarchived. Only creating one of its name says it's there.
//!
//! A thread can have a sidecar (`bottle sidecar configure`): a bottle of a spec of its own, on a
//! runner of its own, `<thread's bottle>-sidecar`, with the thread's repos and remotes, which the
//! thread's bottle reaches as `ssh sidecar`. It's scratch: made just before the thread's bottle is,
//! started with it, and deleted with it, a pause included. One given to a running thread is made and
//! joined to its bottle at once. One that's there is never replaced under a running thread.
//!
//! Inside the bottle, its agent and a shell each run in a shpool session of their own, started by one
//! exec and attached to by another, so closing a terminal only detaches it, and whatever the session
//! started keeps running. shpool passes the session's output straight through, so it's the
//! terminal's own scrollback that has it.

use crate::zones::{Which, Zone};

mod agent;
mod archive;
mod busy;
mod checkouts;
mod claims;
mod detach;
pub mod disks;
mod goal;
mod lifecycle;
pub mod listing;
mod lock;
mod others;
mod pause;
mod record;
mod sessions;
mod sidecar;
mod state;
mod takeover;
mod wanted;
mod within;
mod zone;

pub use crate::zones::Settings;
pub use agent::agent_of;
pub use archive::{archive, archive_now, pause_and_archive, pauses_first, unarchive};
pub use checkouts::{places, unchanged, working};
pub use claims::{Refused, claim, claims, unclaim};
pub use detach::{Clearing, Did, attach_runner, detaching};
pub use goal::{goal, set_goal};
pub use lifecycle::{
    Plan, YourLane, create, delete, delete_branch, drop_review, rename, set_settings, unmerged,
};
pub use listing::listed;
pub use others::{Given, of_other_repos, others_changed, save_others};
pub use pause::{losses, pause, snapshot_idle};
pub use record::{
    Thread, all, archived, exists, is_name, load, load_any, notes_dir, of_bottle, snapshot_size,
    snapshot_taken,
};
use record::{directory, recorded, save, snapshot, taken};
pub use sessions::{Session, attach_command, copy, exec_command, start, stop};
pub use sidecar::{
    Reaches, delete_left_sidecars, set_sidecar, sidecar_shell_command, sidecar_start, sidecar_stop,
};
pub use state::{last_active, recent, state_of, states};
pub use takeover::{Left, takeover, takeover_plan};
pub use wanted::wanted;
pub use within::{Told, Within, told, within};
pub use zone::remove_zone;

/// The directory a thread's repos are checked out in, or, for a thread made before it had more than
/// one, where its own is.
pub const WORKSPACE: &str = crate::specs::WORKSPACE;
/// What a session's programs are told their terminal is. Not the one attached, whose TERM the
/// bottle may have no terminfo for, and which a session outlives.
const TERM: &str = "xterm-256color";

/// Where the thread's next bottle is made: its own runner, else the repo's; None for bottle's
/// default.
pub fn runner_of(zone: &Zone, thread: &Thread) -> Result<Option<String>, String> {
    thread.settings.runner(zone, Which::Own)
}

#[cfg(test)]
mod tests {
    use super::sessions::Program;
    use crate::features;

    #[test]
    fn a_session_runs_as_shpool_takes_it() {
        let run = "sh -c 'script=$BOTTLE_SESSION; unset BOTTLE_SESSION; eval \"$script\"'";
        assert_eq!(Program::shell().command(), format!("{run} shell"));
        let claude = features::load("claude").unwrap().agent.unwrap();
        let notes = [("/repo-notes/app".into(), "repo".into())];
        let program = Program::agent("claude", &claude, &["/workspace/app".into()], &notes);
        assert_eq!(
            program.command(),
            format!("{run} claude repo=/repo-notes/app/rules -- /workspace/app")
        );
        // shpool refuses one with a {, which a script may have.
        assert!(!program.command().contains('{') && claude.session.contains('{'));
    }
}
