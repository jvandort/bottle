//! The repos a thread's bottle checks out: each one's path in the bottle, the archive a snapshot
//! keeps it in, and what its mount is made of. Everything that walks a thread's checkouts (making
//! its bottle, snapshotting and resuming it, what its agent is told) walks this list, so a
//! checkout added here is added everywhere.

use std::path::PathBuf;

use crate::advice::{self, Told};
use crate::engine::{Mount, Needed};
use crate::lanes::{Lane, Place};
use crate::repos::{Repo, is_there};
use crate::task::Task;
use crate::{notes, snapshots};

use super::{Thread, notes_dir};

/// One repo the thread's bottle checks out.
pub(super) struct Checkout {
    /// Where it's checked out in the bottle.
    pub path: String,
    /// Its archive's name in a snapshot (snapshots::archive_name).
    pub archive: String,
    /// What its agent is told it is, and pushes there (advice.rs).
    what: String,
    push: &'static str,
    of: Of,
}

/// What a checkout is of, which says how its mount is made.
enum Of {
    /// A repo it works in, its `own` or another, from `base` (None: the repo's default), served the
    /// thread's lane in it.
    Work {
        own: bool,
        repo: PathBuf,
        base: Option<String>,
        lane: Lane,
        /// Where its shared notes are.
        notes: String,
    },
    /// The thread's own notes, made with their first commit, `first`, if they aren't there.
    Notes { path: PathBuf, first: String },
    /// A store of notes the thread shares.
    Shared(notes::Shared),
}

/// The thread's checkouts, in the order its bottle has them: its repo's, which its sessions start
/// in, the other repos' it works in, its notes, and the notes it shares. The broker's: its notes
/// alone.
pub(super) fn checkouts(repo: &Repo, thread: &Thread) -> Vec<Checkout> {
    let notes = |first: String| Checkout {
        path: notes::MOUNT.into(),
        archive: snapshots::archive_name(notes::MOUNT),
        what: "your personal notes".into(),
        push: advice::MAIN,
        of: Of::Notes {
            path: notes_dir(repo, &thread.name),
            first,
        },
    };
    if thread.broker {
        return vec![notes("The broker's notes".into())];
    }
    let mut all = vec![Checkout {
        path: thread.workspace.clone(),
        archive: snapshots::archive_name(&thread.workspace),
        what: "the work".into(),
        push: advice::BRANCHES,
        of: Of::Work {
            own: true,
            repo: repo.path.clone(),
            base: thread.base.clone(),
            lane: Lane::of(&thread.name),
            notes: thread.repo_notes.clone(),
        },
    }];
    for other in &thread.repos {
        all.push(Checkout {
            path: other.path.clone(),
            archive: snapshots::archive_name(&other.path),
            what: "more of the work, in another repo".into(),
            push: advice::BRANCHES,
            of: Of::Work {
                own: false,
                repo: other.repo.clone(),
                // The thread's base is a branch of its own repo.
                base: None,
                // By its repo's key too: the other repo may have a thread of the same name.
                lane: Lane::of_repos(&repo.key(), &thread.name),
                notes: other.notes.clone(),
            },
        });
    }
    all.push(notes(format!("Notes of thread {}", thread.name)));
    for shared in notes::shared(repo, thread) {
        all.push(Checkout {
            path: shared.mount.clone(),
            archive: snapshots::archive_name(&shared.mount),
            what: format!("notes for every agent in {}", shared.readers),
            push: advice::BRANCHES,
            of: Of::Shared(shared),
        });
    }
    all
}

/// The paths of `checkouts`, in order.
pub(super) fn paths(checkouts: &[Checkout]) -> Vec<String> {
    checkouts.iter().map(|c| c.path.clone()).collect()
}

/// `checkouts` as the agent is told of them, in order.
fn told(checkouts: &[Checkout]) -> Vec<Told> {
    checkouts
        .iter()
        .map(|c| Told {
            path: c.path.clone(),
            what: c.what.clone(),
            push: c.push,
            remote: match &c.of {
                Of::Work {
                    own: false, lane, ..
                } => Some(lane.remote().to_string()),
                _ => None,
            },
            notes: match &c.of {
                Of::Work { notes, .. } => Some(notes.clone()),
                _ => None,
            },
        })
        .collect()
}

/// The mounts the thread's bottle is made with, its stores of notes made first if they aren't
/// there, and what its agent is told of each. Without another repo that isn't there, which resuming
/// refuses first, unless it's told to go on.
pub(super) fn mounts(repo: &Repo, thread: &Thread) -> Result<(Vec<Mount>, Vec<Told>), String> {
    let mut all = checkouts(repo, thread);
    all.retain(Checkout::is_there);
    let told = told(&all);
    let mounts = all
        .into_iter()
        .map(Checkout::mount)
        .collect::<Result<_, _>>()?;
    Ok((mounts, told))
}

/// The thread's mounts of the repos it works in that are there: those whose own features its
/// bottle has.
pub(super) fn work_mounts(repo: &Repo, thread: &Thread) -> Vec<Mount> {
    let mut all = checkouts(repo, thread);
    all.retain(|c| c.is_there() && matches!(c.of, Of::Work { .. }));
    // A work checkout's mount is made of what's recorded: it can't fail.
    all.into_iter().filter_map(|c| c.mount().ok()).collect()
}

/// A repo the thread works in, with its lane there, and where a snapshot has what it's to lose.
#[derive(Debug, PartialEq)]
pub struct Working {
    /// Where it's checked out in the bottle.
    pub path: String,
    /// Where it is here.
    pub repo: PathBuf,
    pub lane: Lane,
    /// Its archive's name in a snapshot, and that of the work found in it (pause::work_script).
    pub archive: String,
    pub work: String,
    /// Whether it's another repo than the thread's own.
    pub other: bool,
}

impl Working {
    /// Whether its repo is there. The thread's own is taken to be: nothing is done to a thread but
    /// from its repo.
    pub fn is_there(&self) -> bool {
        !self.other || is_there(&self.repo)
    }

    /// What to call the repo, a thread of `own`'s: by its name, which another's checkout has.
    pub fn title(&self, own: &Repo) -> String {
        match self.other {
            true => self.path.rsplit('/').next().unwrap_or_default().into(),
            false => own.name.clone(),
        }
    }

    /// `what` of this repo's, for the user to read: as it is in the thread's own repo, and said to
    /// be in another's checkout.
    pub fn name(&self, what: &str) -> String {
        if self.other {
            format!("{what} in {}", self.path)
        } else {
            what.into()
        }
    }
}

/// The repos the thread works in, its own first; none for the broker. Not the stores of notes it
/// shares, whose lanes notes.rs has.
pub fn working(repo: &Repo, thread: &Thread) -> Vec<Working> {
    checkouts(repo, thread)
        .into_iter()
        .filter_map(|c| match c.of {
            Of::Work {
                own, repo, lane, ..
            } => {
                let other = !own;
                Some(Working {
                    // The thread's own keeps the name snapshots have always had.
                    work: if other {
                        snapshots::work_name(&c.path)
                    } else {
                        snapshots::WORK.into()
                    },
                    path: c.path,
                    repo,
                    lane,
                    archive: c.archive,
                    other,
                })
            }
            _ => None,
        })
        .collect()
}

/// The thread's lanes, each with the repo it's in: one in each repo it works in that's there.
pub(super) fn lanes(repo: &Repo, thread: &Thread) -> Vec<(PathBuf, Lane)> {
    working(repo, thread)
        .into_iter()
        .filter(Working::is_there)
        .map(|w| (w.repo, w.lane))
        .collect()
}

/// Where the thread's branches are: its lanes, as places.
pub fn places(repo: &Repo, thread: &Thread) -> Vec<Place> {
    lanes(repo, thread)
        .into_iter()
        .map(|(repo, lane)| Place { repo, lane })
        .collect()
}

/// The other repos the thread works in that aren't there.
pub(super) fn gone(repo: &Repo, thread: &Thread) -> Vec<Working> {
    let mut all = working(repo, thread);
    all.retain(|w| !w.is_there());
    all
}

/// Say which other repos the thread works in aren't there, as its stopped bottle is started: what's
/// mounted of each is empty then (bottle-vm's boot), so its checkout has only what's on the bottle's
/// own disk.
pub(super) fn say_gone(task: &Task, repo: &Repo, thread: &Thread) {
    for one in gone(repo, thread) {
        crate::task::say!(
            task,
            "threads",
            "bottle: the repo of {}'s {}, {}, isn't there, so git can't read its history in the bottle. \
             Its files, and what was committed there, are kept. Put it back, then pause the thread and resume it",
            thread.name,
            one.path,
            one.repo.display()
        );
    }
}

/// For what a command that changes the thread says once it has: what it couldn't change, in each other
/// repo that isn't there. Empty if they all are.
pub fn unchanged(repo: &Repo, thread: &Thread) -> String {
    gone(repo, thread)
        .iter()
        .map(|one| {
            format!(
                " (nothing's changed in the repo of its {}: {} isn't there)",
                one.path,
                one.repo.display()
            )
        })
        .collect()
}

/// Make (or repair) your remote for each of the thread's lanes.
pub(super) fn register_lanes(repo: &Repo, thread: &Thread) -> Result<(), String> {
    for (path, lane) in lanes(repo, thread) {
        lane.register(&path)?;
    }
    Ok(())
}

/// The archive of the checkout at `path`, among `checkouts`; None if none is there (a bottle made
/// before may have a mount elsewhere).
pub(super) fn archive_at<'a>(checkouts: &'a [Checkout], path: &str) -> Option<&'a str> {
    checkouts
        .iter()
        .find(|c| c.path == path)
        .map(|c| c.archive.as_str())
}

impl Checkout {
    /// Whether there's a repo to check out: another the thread works in may be gone.
    pub fn is_there(&self) -> bool {
        match &self.of {
            Of::Work { own, repo, .. } => *own || is_there(repo),
            _ => true,
        }
    }

    /// Its mount, for the bottle to be made with: a store of notes is made first if it isn't
    /// there, with the thread's lane in it.
    pub fn mount(self) -> Result<Mount, String> {
        Ok(match self.of {
            Of::Work {
                own,
                repo,
                base,
                lane,
                ..
            } => Mount {
                path: self.path,
                repo,
                checkout: base,
                remotes: [
                    "origin:fetch=upstream".to_string(),
                    "host:fetch=heads".to_string(),
                ]
                .into_iter()
                .chain(lane.bottle_remotes())
                .collect(),
                fetched: false,
                tracks: None,
                feature: Some(if own { Needed::Must } else { Needed::May }),
            },
            // Fetched, as the shared notes are: nearly all its objects are the agent's, in the
            // bottle already, and a snapshot keeps them; mounted, it would cost a VM one of the
            // few devices it can have on x86_64.
            Of::Notes { path, first } => Mount {
                path: self.path,
                repo: notes::ensure(&path, &first)?,
                checkout: None,
                remotes: notes::remotes(),
                fetched: true,
                tracks: Some(notes::PUSHED_TO.into()),
                feature: None,
            },
            Of::Shared(shared) => Mount {
                path: self.path,
                repo: shared.ensure()?,
                checkout: None,
                remotes: shared.remotes(),
                // Small, and every thread has two: mounted, they'd cost a VM two of the few
                // devices it can have on x86_64.
                fetched: true,
                // Its main is the user's, as they approved it.
                tracks: Some(notes::APPROVED.into()),
                feature: None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::specs::Spec;
    use crate::threads::Settings;
    use crate::threads::record::WorkRepo;
    use serde_json::json;

    /// A repo that's there, for a thread to work in, and the thread with it at /workspace2/tool.
    fn with_tool(tag: &str) -> (PathBuf, Thread) {
        let tool = std::env::temp_dir().join(format!("checkouts-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(tool.join(".git")).unwrap();
        let repos = vec![WorkRepo {
            path: "/workspace2/tool".into(),
            notes: "/repo-notes2/tool".into(),
            repo: tool.clone(),
        }];
        let thread = Thread {
            repos,
            ..thread(false)
        };
        (tool, thread)
    }

    fn thread(broker: bool) -> Thread {
        Thread {
            name: "fix-it".into(),
            bottle: "app-1234-fix-it".into(),
            created: 0.0,
            base: Some("release".into()),
            broker,
            settings: Settings::default(),
            sidecar: None,
            workspace: crate::threads::WORKSPACE.into(),
            repo_notes: notes::REPO_MOUNT.into(),
            repos: Vec::new(),
            coming: Vec::new(),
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
            all.iter().map(|c| c.archive.as_str()).collect::<Vec<_>>(),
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

    /// Word for word, as advice.rs's other fixture is.
    #[test]
    fn a_threads_agent_is_told_of_its_checkouts_as_it_was() {
        let spec = Spec::of(json!({"features": ["tools", "jvm:version=21"], "memory": "8G"}));
        let sidecar = advice::sidecar("box", &spec, "/workspace");
        let repo = Repo::new("project", "/src/project");
        let says = |thread: &Thread| {
            let told = told(&checkouts(&repo, thread));
            advice::advice(&thread.name, &repo.name, &told, &sidecar)
        };
        let was = include_str!("../../tests/fixtures/advice.txt");
        assert_eq!(says(&thread(false)), was);
        // Another repo is a row more, one more that a snapshot keeps, and a section of its own.
        let two = Thread {
            repos: vec![WorkRepo {
                path: "/workspace2/tool".into(),
                notes: "/repo-notes2/tool".into(),
                repo: "/src/tool".into(),
            }],
            ..thread(false)
        };
        let row = "| `/workspace` | the work | `genie/<feature>` branches |\n";
        let notes =
            "| `/repo-notes` | notes for every agent in `project` | `genie/<feature>` branches |\n";
        let with = was
            .replace(
                row,
                &format!(
                    "{row}| `/workspace2/tool` | more of the work, in another repo | `genie/<feature>` branches |\n"
                ),
            )
            .replace(
                notes,
                &format!(
                    "{notes}| `/repo-notes2/tool` | notes for every agent in `tool` | `genie/<feature>` branches |\n"
                ),
            )
            .replace(
                "(`/workspace`, `/notes`, `/repo-notes`",
                "(`/workspace`, `/workspace2/tool`, `/notes`, `/repo-notes`, `/repo-notes2/tool`",
            );
        let said = says(&two);
        let from = said.find("\n## Your other repos\n").unwrap();
        let to = said.find("\n## Your notes\n").unwrap();
        assert_eq!(said[..from].to_string() + &said[to..], with);
        assert_eq!(
            said[from..to].replace(&repo.key(), "project-1234"),
            include_str!("../../tests/fixtures/advice-others.txt")
        );
    }

    #[test]
    fn the_work_is_mounted_from_its_base_and_served_the_lane() {
        let repo = Repo::new("app", "/src/app");
        let work = checkouts(&repo, &thread(false)).remove(0).mount().unwrap();
        assert_eq!(work.repo, PathBuf::from("/src/app"));
        assert_eq!(work.checkout.as_deref(), Some("release"));
        assert_eq!(
            work.remotes,
            [
                "origin:fetch=upstream",
                "host:fetch=heads",
                "agent:fetch=ns/fix-it-out,push=ns/fix-it-out",
                "user:fetch=ns/fix-it-in"
            ]
        );
        assert!(!work.fetched);
        assert_eq!(work.tracks, None);
    }

    #[test]
    fn a_thread_checks_out_the_other_repos_it_has_after_its_own_each_with_a_lane_there() {
        let repo = Repo::new("app", "/src/app");
        let (at, thread) = with_tool("has");
        let mut all = checkouts(&repo, &thread);
        assert_eq!(
            paths(&all),
            [
                "/workspace",
                "/workspace2/tool",
                "/notes",
                "/repo-notes",
                "/repo-notes2/tool",
                "/global-notes"
            ]
        );
        assert_eq!(
            archive_at(&all, "/workspace2/tool"),
            Some("workspace2-tool.tar.gz")
        );
        let lane = Lane::of_repos(&repo.key(), "fix-it");
        let tool = all.remove(1).mount().unwrap();
        assert_eq!(tool.repo, at);
        assert_eq!(tool.checkout, None);
        assert_eq!(tool.remotes[2..], lane.bottle_remotes());
        assert_eq!(
            lanes(&repo, &thread),
            [
                (PathBuf::from("/src/app"), Lane::of("fix-it")),
                (at.clone(), lane)
            ]
        );
        let [own, tool] = &working(&repo, &thread)[..] else {
            panic!("it works in two repos")
        };
        assert_eq!((own.work.as_str(), &*own.name("x")), ("work.txt", "x"));
        assert_eq!(
            (tool.work.as_str(), &*tool.name("x")),
            ("work-workspace2-tool.txt", "x in /workspace2/tool")
        );
        assert_eq!(unchanged(&repo, &thread), "");
        // Gone, it's still the thread's, but has no lane to do anything with.
        std::fs::remove_dir_all(&at).unwrap();
        assert_eq!(working(&repo, &thread).len(), 2);
        assert_eq!(lanes(&repo, &thread).len(), 1);
        assert!(!checkouts(&repo, &thread)[1].is_there());
        assert!(unchanged(&repo, &thread).contains("/workspace2/tool"));
    }

    #[test]
    fn the_broker_checks_out_its_notes_alone() {
        let repo = Repo::new("broker", "/home/broker");
        assert_eq!(paths(&checkouts(&repo, &thread(true))), ["/notes"]);
        assert!(lanes(&repo, &thread(true)).is_empty());
    }

    #[test]
    fn a_thread_has_its_lane_in_its_repo() {
        let repo = Repo::new("app", "/src/app");
        assert_eq!(
            lanes(&repo, &thread(false)),
            [(PathBuf::from("/src/app"), Lane::of("fix-it"))]
        );
    }
}
