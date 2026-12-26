//! Sizes on disk: what only a thread or one of its branches holds in git, and a directory's.
//!
//! What a thread holds in git takes a walk of the repo (`git rev-list --disk-usage`), up to half a
//! second in a big one, so the menu draws without them and fills them in as they come: a Walk says
//! what to walk, and `run` walks a list of them, a few at a time.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How many walks run at once, at most, unless BOTTLE_WALKS says: fewer on a machine with fewer
/// CPUs. On a 12-CPU Mac, gradle's 14 threads' walks took 1.19s one at a time, 0.45s 4 at once,
/// 0.32s 8 at once, and longer again from 10 (walks_benchmark): past 8 they only contend.
const WALKERS: usize = 8;

/// What a size takes working out, which is too slow to wait on before drawing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Walk {
    /// A walk of `repo`: the disk size of the objects `revs` reach and no ref does but those
    /// `excluded` matches (globs of whole refnames, `*` matching `/` too). HEAD isn't a ref here:
    /// a branch excluded is no less deleted for being checked out.
    Git {
        repo: PathBuf,
        revs: Vec<String>,
        excluded: Vec<String>,
    },
    /// The disk space of what's under a directory (dir_size): a few milliseconds each, but a
    /// thread's notes each, and slower at once than one after another, on a Mac.
    Dir(PathBuf),
    /// All of these together: what a thread holds in each repo it works in. None if one can't be had.
    All(Vec<Walk>),
}

impl Walk {
    pub fn size(&self) -> Option<u64> {
        let (repo, revs, excluded) = match self {
            Walk::Dir(path) => return dir_size(path),
            Walk::All(walks) => return walks.iter().map(Walk::size).sum(),
            Walk::Git {
                repo,
                revs,
                excluded,
            } => (repo, revs, excluded),
        };
        let mut args = vec![
            "rev-list".to_string(),
            "--objects".into(),
            "--disk-usage".into(),
        ];
        args.extend(revs.iter().cloned());
        args.push("--not".into());
        args.extend(excluded.iter().map(|e| format!("--exclude={e}")));
        // Every ref, as --all, but not HEAD, which is the branch checked out.
        args.push("--glob=*".into());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        crate::git::git(&args, Some(repo)).ok()?.trim().parse().ok()
    }
}

/// A size: known (None if it couldn't be had), or its walk still to come.
#[derive(Debug, Clone, PartialEq)]
pub enum Size {
    Known(Option<u64>),
    Pending(Walk),
}

impl Size {
    /// As a table shows it: "1.2M", "-" for none, "…" for one to come.
    pub fn shown(&self) -> String {
        match self {
            Size::Known(Some(n)) => crate::cli::output::human_size(*n),
            Size::Known(None) => "-".into(),
            Size::Pending(_) => "…".into(),
        }
    }
}

/// How many walks run at once: BOTTLE_WALKS, else WALKERS, or as many as there are CPUs if fewer.
pub fn walkers() -> usize {
    std::env::var("BOTTLE_WALKS")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            WALKERS.min(cpus)
        })
}

/// Walk each of `walks`, `walkers` at once, in their order, each size given to `done` with how
/// long it took as it comes. Returns once they're all done.
pub fn run(walks: Vec<Walk>, walkers: usize, done: impl Fn(Walk, Option<u64>, Duration) + Sync) {
    let queue = Mutex::new(VecDeque::from(walks));
    let next = || queue.lock().unwrap_or_else(|p| p.into_inner()).pop_front();
    std::thread::scope(|scope| {
        for _ in 0..walkers.max(1) {
            scope.spawn(|| {
                // Their processes are their own: not what a command, or a view, spent drawing.
                crate::timing::untimed(|| {
                    while let Some(walk) = next() {
                        let start = Instant::now();
                        let size = walk.size();
                        done(walk, size, start.elapsed());
                    }
                })
            });
        }
    });
}

/// The disk space of what's under `path`, as `du` gives it: the blocks its files take, links not
/// followed. None if there's nothing there.
pub fn dir_size(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    let mut total = meta.blocks() * 512;
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).ok()?.flatten() {
            total += dir_size(&entry.path()).unwrap_or(0);
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_s_size_is_its_files_blocks() {
        let tmp = crate::tempdir::Dir::new();
        let dir = tmp.path().join("notes");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a"), "x".repeat(100_000)).unwrap();
        std::fs::write(dir.join("sub/b"), "y".repeat(50_000)).unwrap();
        let size = dir_size(&dir).unwrap();
        assert!((150_000..200_000).contains(&size), "{size}");
        assert_eq!(dir_size(&tmp.path().join("nothing")), None);
    }

    #[test]
    fn every_walk_is_done_once_whatever_the_walkers() {
        let tmp = crate::tempdir::Dir::new();
        let repo = crate::tempdir::repo(&tmp.path().join("r"));
        let walk = |n: usize| Walk::Git {
            repo: repo.clone(),
            revs: vec!["HEAD".into()],
            excluded: vec![format!("refs/heads/none-{n}")],
        };
        for walkers in [1, 3, 20] {
            let seen = Mutex::new(Vec::new());
            run((0..7).map(walk).collect(), walkers, |w, size, _| {
                // HEAD is reached by HEAD itself, which --all has: nothing only it holds.
                assert_eq!(size, Some(0));
                seen.lock().unwrap().push(w);
            });
            let mut seen = seen.into_inner().unwrap();
            seen.sort_by_key(|w| format!("{w:?}"));
            assert_eq!(seen, (0..7).map(walk).collect::<Vec<_>>());
        }
    }

    /// How long a repo's threads' walks take, by how many run at once: BOTTLE_BENCH_REPO's, say
    /// your biggest's. Run it with:
    ///
    /// ```sh
    /// BOTTLE_BENCH_REPO=~/work/gradle cargo test -p bottle --bin bottle walks_benchmark -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore]
    fn walks_benchmark() {
        let repo: PathBuf = std::env::var_os("BOTTLE_BENCH_REPO")
            .expect("BOTTLE_BENCH_REPO: the repo whose walks to time")
            .into();
        let refs = crate::lanes::Refs::read(&repo).unwrap();
        let threads = refs.threads();
        let walks: Vec<Walk> = threads
            .iter()
            .map(|t| refs.walk(&repo, &crate::lanes::Lane::of(t)))
            .collect();
        let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
        let most = walks.len().min(cpus.max(8));
        let mut levels = vec![1, 2];
        levels.extend((4..=most).step_by(2));
        if !levels.contains(&most) {
            levels.push(most);
        }
        println!(
            "{} threads' walks in {}, {cpus} CPUs",
            walks.len(),
            repo.display()
        );
        // Once first, for the disk's cache to be as warm for the first level as for the rest.
        run(walks.clone(), most, |_, _, _| {});
        let secs = |d: &Duration| d.as_secs_f64();
        println!("at once  wall    mean    p50     max     sum");
        let mut alone = Vec::new();
        for &walkers in &levels {
            let took = Mutex::new(Vec::new());
            let start = Instant::now();
            run(walks.clone(), walkers, |w, _, d| {
                took.lock().unwrap().push((w, d))
            });
            let wall = start.elapsed();
            let took = took.into_inner().unwrap();
            let mut each: Vec<Duration> = took.iter().map(|(_, d)| *d).collect();
            each.sort();
            let sum: Duration = each.iter().sum();
            println!(
                "{walkers:>7}  {:.3}s  {:.3}s  {:.3}s  {:.3}s  {:.3}s",
                secs(&wall),
                secs(&sum) / each.len() as f64,
                secs(&each[each.len() / 2]),
                secs(each.last().unwrap()),
                secs(&sum),
            );
            if walkers == 1 {
                alone = took;
            }
        }
        println!("\none at a time, slowest first:");
        alone.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (walk, took) in alone {
            let thread = &threads[walks.iter().position(|w| *w == walk).unwrap()];
            println!("  {:.3}s  {thread}", secs(&took));
        }
    }
}
