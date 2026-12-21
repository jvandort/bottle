//! The repos a thread's bottle checks out: each one's path in the bottle, the archive a snapshot
//! keeps it in, and what its mount is made of. Everything that walks a thread's checkouts (making
//! its bottle, snapshotting and resuming it, what its agent is told) walks this list, so a
//! checkout added here is added everywhere.

use std::path::PathBuf;

use crate::engine::Mount;
use crate::repos::Repo;
use crate::{lanes, notes, snapshots};

use super::{Thread, WORKSPACE, notes_dir};

/// One repo the thread's bottle checks out.
pub(super) struct Checkout {
    /// Where it's checked out in the bottle.
    pub path: &'static str,
    /// Its archive's name in a snapshot.
    pub archive: &'static str,
    of: Of,
}

/// What a checkout is of, which says how its mount is made.
enum Of {
    /// The thread's repo, from `base` (None: the repo's default), served the thread's lane.
    Work {
        repo: PathBuf,
        base: Option<String>,
        lane: Vec<String>,
    },
    /// The thread's own notes, made with their first commit, `first`, if they aren't there.
    Notes { path: PathBuf, first: String },
    /// A store of notes the thread shares.
    Shared(notes::Shared),
}

/// The thread's checkouts, in the order its bottle has them: its repo's, which its sessions start
/// in, its notes, and the notes it shares. The broker's: its notes alone.
pub(super) fn checkouts(repo: &Repo, thread: &Thread) -> Vec<Checkout> {
    let notes = |first: String| Checkout {
        path: notes::MOUNT,
        archive: snapshots::NOTES_ARCHIVE,
        of: Of::Notes {
            path: notes_dir(repo, &thread.name),
            first,
        },
    };
    if thread.broker {
        return vec![notes("The broker's notes".into())];
    }
    let mut all = vec![
        Checkout {
            path: WORKSPACE,
            archive: snapshots::WORKSPACE_ARCHIVE,
            of: Of::Work {
                repo: repo.path.clone(),
                base: thread.base.clone(),
                lane: lanes::bottle_remotes(&thread.name),
            },
        },
        notes(format!("Notes of thread {}", thread.name)),
    ];
    for shared in notes::shared(repo, &thread.name) {
        all.push(Checkout {
            path: shared.mount,
            archive: shared_archive(shared.mount),
            of: Of::Shared(shared),
        });
    }
    all
}

/// The archive of a shared store's checkout.
fn shared_archive(mount: &str) -> &'static str {
    if mount == notes::GLOBAL_MOUNT {
        snapshots::GLOBAL_NOTES_ARCHIVE
    } else {
        snapshots::REPO_NOTES_ARCHIVE
    }
}

/// The paths of `checkouts`, in order.
pub(super) fn paths(checkouts: &[Checkout]) -> Vec<&'static str> {
    checkouts.iter().map(|c| c.path).collect()
}

/// The mounts the thread's bottle is made with, its stores of notes made first if they aren't
/// there, and their paths.
pub(super) fn mounts(
    repo: &Repo,
    thread: &Thread,
) -> Result<(Vec<Mount>, Vec<&'static str>), String> {
    let all = checkouts(repo, thread);
    let kept = paths(&all);
    let mounts = all
        .into_iter()
        .map(Checkout::mount)
        .collect::<Result<_, _>>()?;
    Ok((mounts, kept))
}

/// The archive of the checkout at `path`, among `checkouts`; None if none is there (a bottle made
/// before may have a mount elsewhere).
pub(super) fn archive_at(checkouts: &[Checkout], path: &str) -> Option<&'static str> {
    checkouts.iter().find(|c| c.path == path).map(|c| c.archive)
}

impl Checkout {
    /// Its mount, for the bottle to be made with: a store of notes is made first if it isn't
    /// there, with the thread's lane in it.
    pub fn mount(self) -> Result<Mount, String> {
        Ok(match self.of {
            Of::Work { repo, base, lane } => Mount {
                path: self.path.into(),
                repo,
                checkout: base,
                remotes: lane,
                fetched: false,
                tracks: None,
            },
            // Fetched, as the shared notes are: nearly all its objects are the agent's, in the
            // bottle already, and a snapshot keeps them; mounted, it would cost a VM one of the
            // few devices it can have on x86_64.
            Of::Notes { path, first } => Mount {
                path: self.path.into(),
                repo: notes::ensure(&path, &first)?,
                checkout: None,
                remotes: notes::remotes(),
                fetched: true,
                tracks: Some(notes::PUSHED_TO.into()),
            },
            Of::Shared(shared) => Mount {
                path: self.path.into(),
                repo: shared.ensure()?,
                checkout: None,
                remotes: shared.remotes(),
                // Small, and every thread has two: mounted, they'd cost a VM two of the few
                // devices it can have on x86_64.
                fetched: true,
                // Its main is the user's, as they approved it.
                tracks: Some(notes::APPROVED.into()),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::Settings;

    fn thread(broker: bool) -> Thread {
        Thread {
            name: "fix-it".into(),
            bottle: "app-1234-fix-it".into(),
            created: 0.0,
            base: Some("release".into()),
            broker,
            settings: Settings::default(),
            sidecar: None,
            archived: None,
        }
    }

    #[test]
    fn a_thread_checks_out_its_repo_first_then_its_notes_and_the_notes_it_shares() {
        let repo = Repo::new("app", "/src/app");
        let all = checkouts(&repo, &thread(false));
        assert_eq!(
            paths(&all),
            ["/workspace", "/notes", "/repo-notes", "/global-notes"]
        );
        assert_eq!(
            all.iter().map(|c| c.archive).collect::<Vec<_>>(),
            [
                "workspace.tar.gz",
                "notes.tar.gz",
                "repo-notes.tar.gz",
                "global-notes.tar.gz"
            ]
        );
        assert_eq!(archive_at(&all, "/repo-notes"), Some("repo-notes.tar.gz"));
        assert_eq!(archive_at(&all, "/elsewhere"), None);
    }

    #[test]
    fn the_work_is_mounted_from_its_base_and_served_the_lane() {
        let repo = Repo::new("app", "/src/app");
        let work = checkouts(&repo, &thread(false)).remove(0).mount().unwrap();
        assert_eq!(work.repo, PathBuf::from("/src/app"));
        assert_eq!(work.checkout.as_deref(), Some("release"));
        assert_eq!(work.remotes, lanes::bottle_remotes("fix-it"));
        assert!(!work.fetched);
        assert_eq!(work.tracks, None);
    }

    #[test]
    fn the_broker_checks_out_its_notes_alone() {
        let repo = Repo::new("broker", "/home/broker");
        assert_eq!(paths(&checkouts(&repo, &thread(true))), ["/notes"]);
    }
}
