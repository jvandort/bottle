//! What a repo holds of its threads beside their lanes: your branches of their branches, curate's
//! reviews of them, and the clean lines dropped reviews left. Which thread's each is, if any, so
//! a thread's view can show what's its and the repo's what no thread there is has.
//!
//! A branch of yours is a thread's branch's if it tracks it (`branch.<name>.remote` its remote,
//! bottle/<thread>, or bottle/<repo key>/<thread> for one of another repo's that works in this one
//! too, and `.merge` the branch), which outlasts the branch and even the remote, or if
//! curate named it for it, `<branch>@bottle/<thread>`. Otherwise only its name can say, and only
//! of a thread that has a branch of that name. A review is its working line's, which it keeps
//! the name of after the branch is gone. A clean line, `curate/<working>`, that no review has is
//! a dropped review's, which curate kept for commits nothing else has.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use crate::git::git;
use crate::lanes::REMOTE_PREFIX;

/// A thread's branch: the thread's name and the branch's. Another repo's thread is `<repo
/// key>/<thread>`, as its remote here has it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Of {
    pub thread: String,
    pub branch: String,
}

/// A branch of yours: its short name, its commit, and the thread's branch it tracks, if it does.
#[derive(Debug, Clone, PartialEq)]
pub struct Local {
    pub name: String,
    pub commit: String,
    pub of: Option<Of>,
    /// It tracks a branch of a remote that's no thread's (your main, origin's): never a thread's
    /// by its name.
    pub elsewhere: bool,
}

impl Local {
    /// How many commits deleting it from `repo` loses for good: none, if it's gone.
    pub fn loses(&self, repo: &Path) -> Result<usize, String> {
        loses(repo, &format!("refs/heads/{}", self.name), &[])
    }

    /// Deletes it from `repo`, merged or not.
    pub fn delete(&self, repo: &Path) -> Result<(), String> {
        git(&["branch", "-D", &self.name], Some(repo)).map(|_| ())
    }
}

/// A curate review, as `curate list --porcelain` gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub id: String,
    /// Its working line's short name, which it keeps after the branch is gone.
    pub working: String,
    /// Its clean line, a full refname.
    pub clean: String,
    /// The ref with its approved set.
    pub approvals: String,
    /// Whether its working line's still there.
    pub working_there: bool,
    pub of: Option<Of>,
    /// Its working line tracks a remote that's no thread's.
    pub elsewhere: bool,
}

impl Review {
    /// How many commits its clean line has that nothing else has, which dropping it loses for good.
    pub fn loses(&self, repo: &Path) -> Result<usize, String> {
        loses(repo, &self.clean, &[&self.approvals])
    }
}

/// As only_on, but none if there's no `refname`.
fn loses(repo: &Path, refname: &str, also: &[&str]) -> Result<usize, String> {
    if !crate::git::succeeds(&["rev-parse", "-q", "--verify", refname], Some(repo)) {
        return Ok(0);
    }
    only_on(repo, refname, also)
}

/// What a repo holds of threads beside their lanes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Remnants {
    /// Your branches, but for curate's clean lines.
    pub locals: Vec<Local>,
    pub reviews: Vec<Review>,
    /// The clean lines no review has: dropped reviews'.
    pub dropped: Vec<Local>,
}

/// The thread's branch a branch of yours named `name` is, by what it tracks (`remote`, `merge`,
/// from its config), or the name curate gives one it reads for a branch whose name is taken.
fn of(name: &str, tracks: Option<&(String, String)>) -> Option<Of> {
    if let Some((remote, merge)) = tracks
        && let Some(thread) = remote.strip_prefix(REMOTE_PREFIX)
    {
        let branch = merge.strip_prefix("refs/heads/").unwrap_or(merge);
        return Some(Of {
            thread: thread.into(),
            branch: branch.into(),
        });
    }
    let (branch, remote) = name.rsplit_once('@')?;
    Some(Of {
        thread: remote.strip_prefix(REMOTE_PREFIX)?.into(),
        branch: branch.into(),
    })
}

impl Remnants {
    /// Read from `repo`: its branches and what they track, and curate's reviews if it has any.
    pub fn read(repo: &Path) -> Result<Remnants, String> {
        let heads = git(
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname:lstrip=2)",
                "refs/heads/",
            ],
            Some(repo),
        )?;
        // branch.<name>.remote and .merge: <name> can hold dots, the key's last part can't.
        let config = crate::git::git(
            &["config", "--get-regexp", r"^branch\..*\.(remote|merge)$"],
            Some(repo),
        )
        .unwrap_or_default();
        let mut tracks: BTreeMap<&str, (String, String)> = BTreeMap::new();
        for line in config.lines() {
            let Some((key, value)) = line.split_once(' ') else {
                continue;
            };
            let Some(key) = key.strip_prefix("branch.") else {
                continue;
            };
            if let Some(name) = key.strip_suffix(".remote") {
                tracks.entry(name).or_default().0 = value.into();
            } else if let Some(name) = key.strip_suffix(".merge") {
                tracks.entry(name).or_default().1 = value.into();
            }
        }
        // Tracking a remote, but not a thread's.
        let elsewhere = |name: &str| {
            tracks
                .get(name)
                .is_some_and(|(remote, _)| !remote.is_empty() && !remote.starts_with(REMOTE_PREFIX))
        };
        let mut reviews = read_reviews(repo);
        let clean: Vec<&str> = reviews.iter().map(|r| r.clean.as_str()).collect();
        let mut remnants = Remnants::default();
        let mut there = BTreeSet::new();
        for (commit, name) in heads.lines().filter_map(|l| l.split_once(' ')) {
            there.insert(name.to_string());
            let local = Local {
                name: name.into(),
                commit: commit.into(),
                of: of(name, tracks.get(name)),
                elsewhere: elsewhere(name),
            };
            match name.strip_prefix("curate/") {
                // Its review's, if one has it; else a dropped review's, its working line's.
                Some(working) => {
                    if !clean.contains(&format!("refs/heads/{name}").as_str()) {
                        remnants.dropped.push(Local {
                            of: of(working, tracks.get(working)),
                            elsewhere: elsewhere(working),
                            ..local
                        });
                    }
                }
                None => remnants.locals.push(local),
            }
        }
        for review in &mut reviews {
            review.working_there = there.contains(&review.working);
            review.of = of(&review.working, tracks.get(review.working.as_str()));
            review.elsewhere = elsewhere(&review.working);
        }
        remnants.reviews = reviews;
        Ok(remnants)
    }

    /// What's `thread`'s, whose lanes have the branches `lanes`: by what it tracks, or by a name
    /// one of them has. Each with its branch.
    pub fn of_thread(&self, thread: &str, lanes: &[String]) -> Remnants {
        let mine = |name: &str, of: &Option<Of>, elsewhere: bool| -> Option<Of> {
            match of {
                Some(of) => (of.thread == thread).then(|| of.clone()),
                None if elsewhere => None,
                None => lanes.iter().any(|b| b == name).then(|| Of {
                    thread: thread.into(),
                    branch: name.into(),
                }),
            }
        };
        let locals = |all: &[Local], named: fn(&str) -> &str| -> Vec<Local> {
            all.iter()
                .filter_map(|l| {
                    let of = mine(named(&l.name), &l.of, l.elsewhere)?;
                    Some(Local {
                        of: Some(of),
                        ..l.clone()
                    })
                })
                .collect()
        };
        Remnants {
            locals: locals(&self.locals, |n| n),
            dropped: locals(&self.dropped, |n| n.strip_prefix("curate/").unwrap_or(n)),
            reviews: self
                .reviews
                .iter()
                .filter_map(|r| {
                    let of = mine(&r.working, &r.of, r.elsewhere)?;
                    Some(Review {
                        of: Some(of),
                        ..r.clone()
                    })
                })
                .collect(),
        }
    }

    /// Every thread one of these is of, by what it tracks or curate's name for it, there or not.
    pub fn threads(&self) -> BTreeSet<&str> {
        let locals = self.locals.iter().chain(&self.dropped).map(|l| &l.of);
        locals
            .chain(self.reviews.iter().map(|r| &r.of))
            .flatten()
            .map(|of| of.thread.as_str())
            .collect()
    }

    /// What's left of threads that aren't `threads`: the repo's, archived ones among them, which
    /// keep theirs, and other repos' that work in it (threads::of_other_repos). None of those, and whose lanes have `lanes`: your branches that track a thread that's gone,
    /// reviews whose working line is gone or a gone thread's, and dropped reviews' clean lines
    /// that no thread has.
    pub fn left_over(&self, threads: &[String], lanes: &BTreeMap<String, Vec<String>>) -> Remnants {
        let a_thread = |name: &str, of: &Option<Of>, elsewhere: bool| match of {
            Some(of) => threads.contains(&of.thread),
            None => !elsewhere && lanes.values().any(|bs| bs.iter().any(|b| b == name)),
        };
        Remnants {
            locals: self
                .locals
                .iter()
                .filter(|l| l.of.is_some() && !a_thread(&l.name, &l.of, l.elsewhere))
                .cloned()
                .collect(),
            dropped: self
                .dropped
                .iter()
                .filter(|l| {
                    let working = l.name.strip_prefix("curate/").unwrap_or(&l.name);
                    !a_thread(working, &l.of, l.elsewhere)
                })
                .cloned()
                .collect(),
            reviews: self
                .reviews
                .iter()
                .filter(|r| match &r.of {
                    Some(_) => !a_thread(&r.working, &r.of, r.elsewhere),
                    None => !r.working_there && !a_thread(&r.working, &None, r.elsewhere),
                })
                .cloned()
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.locals.is_empty() && self.reviews.is_empty() && self.dropped.is_empty()
    }
}

/// curate's reviews in `repo`, none if it has none or there's no curate to ask. Not asked at all
/// in a repo curate has never reviewed in.
fn read_reviews(repo: &Path) -> Vec<Review> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() && !dot_git.join("curate").join("sessions").is_dir() {
        return Vec::new();
    }
    let out = crate::timing::timed(
        || format!("{} list --porcelain", crate::review::curate()),
        || {
            Command::new(crate::review::curate())
                .args(["list", "--porcelain"])
                .current_dir(repo)
                .output()
        },
    );
    let Ok(out) = out else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            let [id, working, clean, _base, approvals, ..] = fields[..] else {
                return None;
            };
            Some(Review {
                id: id.into(),
                working: working
                    .strip_prefix("refs/heads/")
                    .unwrap_or(working)
                    .into(),
                clean: clean.into(),
                approvals: approvals.into(),
                working_there: false,
                of: None,
                elsewhere: false,
            })
        })
        .collect()
}

/// How many commits `refname` has that no other ref does, `also` aside too: what deleting it
/// loses for good. HEAD isn't counted, a branch checked out being no less deleted.
pub fn only_on(repo: &Path, refname: &str, also: &[&str]) -> Result<usize, String> {
    let mut args = vec![
        "rev-list".to_string(),
        "--count".into(),
        refname.into(),
        "--not".into(),
        format!("--exclude={refname}"),
    ];
    args.extend(also.iter().map(|a| format!("--exclude={a}")));
    args.push("--glob=*".into());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    git(&args, Some(repo))?
        .trim()
        .parse()
        .map_err(|e| format!("rev-list: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tempdir::{self, git as g};

    /// A repo with thread t's branch genie/t-1, and yours of it: tracking it, named as curate
    /// names one, of its name only, one tracking deleted thread gone's, and main. And a clean
    /// line no review has.
    fn repo() -> (tempdir::Dir, std::path::PathBuf) {
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("r"));
        let p = path.to_str().unwrap().to_string();
        let git = |args: &[&str]| g(&[&["-C", p.as_str()], args].concat());
        for branch in [
            "tracking",
            "genie/t-1@bottle/t",
            "genie/t-1",
            "old",
            "curate/genie/t-1",
        ] {
            git(&["branch", branch]);
        }
        for (branch, remote, merge) in [
            ("tracking", "bottle/t", "refs/heads/genie/t-1"),
            ("old", "bottle/gone", "refs/heads/genie/gone-1"),
            ("main", "origin", "refs/heads/main"),
        ] {
            git(&["config", &format!("branch.{branch}.remote"), remote]);
            git(&["config", &format!("branch.{branch}.merge"), merge]);
        }
        (tmp, path)
    }

    fn of(thread: &str, branch: &str) -> Option<Of> {
        Some(Of {
            thread: thread.into(),
            branch: branch.into(),
        })
    }

    #[test]
    fn your_branches_are_a_threads_by_what_they_track_or_their_name() {
        let (_tmp, path) = repo();
        let all = Remnants::read(&path).unwrap();
        let by_name = |name: &str| {
            all.locals
                .iter()
                .find(|l| l.name == name)
                .unwrap()
                .of
                .clone()
        };
        assert_eq!(by_name("tracking"), of("t", "genie/t-1"));
        assert_eq!(by_name("genie/t-1@bottle/t"), of("t", "genie/t-1"));
        assert_eq!(by_name("old"), of("gone", "genie/gone-1"));
        assert_eq!(by_name("genie/t-1"), None);
        assert_eq!(by_name("main"), None);
        // No review has curate/genie/t-1: a dropped one's, and no branch of yours.
        assert_eq!(all.dropped.len(), 1);
        assert_eq!(all.dropped[0].name, "curate/genie/t-1");
        assert!(all.reviews.is_empty());
        // t's: those that track it, and the one of a name its lanes have.
        let ts = all.of_thread("t", &["genie/t-1".into()]);
        let mut names: Vec<&str> = ts.locals.iter().map(|l| l.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["genie/t-1", "genie/t-1@bottle/t", "tracking"]);
        assert_eq!(ts.dropped.len(), 1);
        // Without a branch of that name, only what tracks it.
        assert_eq!(all.of_thread("t", &[]).locals.len(), 2);
        // Your main, tracking origin's, is never a thread's for its name: not if an agent
        // pushed a main to its lane.
        let with_main = all.of_thread("t", &["main".into()]);
        assert!(with_main.locals.iter().all(|l| l.name != "main"));
        // Left over: what tracks a thread there isn't. A clean line of a name a thread has
        // is that thread's.
        let lanes = BTreeMap::from([("t".to_string(), vec!["genie/t-1".to_string()])]);
        let left = all.left_over(&["t".into()], &lanes);
        assert_eq!(
            left.locals
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>(),
            ["old"]
        );
        assert!(left.dropped.is_empty());
        assert_eq!(all.left_over(&[], &BTreeMap::new()).dropped.len(), 1);
    }

    #[test]
    fn what_only_a_ref_has() {
        let (_tmp, path) = repo();
        let p = path.to_str().unwrap();
        g(&["-C", p, "switch", "-q", "old"]);
        g(&["-C", p, "commit", "-q", "--allow-empty", "-m", "only old's"]);
        g(&["-C", p, "switch", "-q", "main"]);
        assert_eq!(only_on(&path, "refs/heads/old", &[]), Ok(1));
        assert_eq!(only_on(&path, "refs/heads/tracking", &[]), Ok(0));
        // Checked out, it's no less only its.
        g(&["-C", p, "switch", "-q", "old"]);
        assert_eq!(only_on(&path, "refs/heads/old", &[]), Ok(1));
    }

    #[test]
    fn what_deleting_one_loses() {
        let (_tmp, path) = repo();
        let p = path.to_str().unwrap();
        g(&["-C", p, "switch", "-q", "old"]);
        g(&["-C", p, "commit", "-q", "--allow-empty", "-m", "only old's"]);
        g(&["-C", p, "switch", "-q", "main"]);
        let all = Remnants::read(&path).unwrap();
        let old = all.locals.iter().find(|l| l.name == "old").unwrap();
        assert_eq!(old.loses(&path), Ok(1));
        // Not merged, and deleted all the same. Gone, it has nothing to lose.
        old.delete(&path).unwrap();
        let left = Remnants::read(&path).unwrap();
        assert!(left.locals.iter().all(|l| l.name != "old"));
        assert_eq!(old.loses(&path), Ok(0));
        // A review's clean line, but for what its own approvals keep.
        g(&["-C", p, "switch", "-q", "tracking"]);
        g(&["-C", p, "commit", "-q", "--allow-empty", "-m", "clean"]);
        g(&["-C", p, "update-ref", "refs/curate/approvals/1", "HEAD"]);
        g(&["-C", p, "switch", "-q", "main"]);
        let review = Review {
            id: "1".into(),
            working: "gone".into(),
            clean: "refs/heads/tracking".into(),
            approvals: "refs/curate/approvals/1".into(),
            working_there: false,
            of: None,
            elsewhere: false,
        };
        assert_eq!(review.loses(&path), Ok(1));
    }
}
