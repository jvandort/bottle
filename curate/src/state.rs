//! What a review is, where it's kept, and the invariant that protects it.
//!
//! State that matters goes in a ref. The approved set is `refs/curate/<clean>`, a real commit
//! with a reflog. The index files under `.git/curate` are a cache, and can be deleted freely.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::error::{Refused, Result};
use crate::gitcmd::{Git, Objects, Runner, commit_tree};
use crate::timing::note;

/// The tool's version.
pub const VERSION: &str = "0.1";

/// The layout on disk under .git/curate.
///
/// Bump it when a curate that predates your change would misread what it finds, such as a file
/// renamed or moved, a format altered, or a meaning changed. Don't bump it for something purely
/// additive that an older curate ignores harmlessly. A bump costs every user of an older curate
/// an error, so spend it on real breakage.
///
/// What happens then is handled in `check_state_version` and nowhere else, because that's the
/// only place the number is read:
///
/// - A higher number than this curate knows is refused. Half-understanding state a newer curate
///   wrote is how approvals get lost.
/// - A lower number is migrated, by deleting the index files and letting them rebuild from the
///   ref. They're a cache, so that's a complete migration for any change confined to them.
///
/// If you ever change something the caches don't cover, such as the session layout or the shape
/// of a paused fixup, deleting them is no longer enough. The bump has to arrive with code in the
/// migration that understands the older shape.
///
/// TODO: The next bump, when there's a real reason for one, should also rename the mode
/// "review" on disk to "read", which is its name everywhere else. Not worth a bump on its own.
pub const STATE_VERSION: u32 = 1;

/// Clean lines live in their own namespace.
pub const CLEAN_PREFIX: &str = "curate";

/// Which of a review's two branches you're on, and so what the live index holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No review is the one you're in.
    None,
    /// On the working line, with git's own index, to write code.
    Write,
    /// On the clean line, with the approved set as the index, to read your files against it.
    Read,
}

impl Mode {
    /// The mode as .git/curate/mode spells it. Read is "review" there, its name until it became
    /// `curate read`, kept so state stays the same for every curate (see STATE_VERSION's TODO).
    pub fn on_disk(self) -> &'static str {
        match self {
            Mode::None => "none",
            Mode::Write => "write",
            Mode::Read => "review",
        }
    }

    fn from_disk(text: &str) -> Mode {
        match text {
            "review" => Mode::Read,
            "write" => Mode::Write,
            _ => Mode::None,
        }
    }

    /// The other of the two a review has.
    pub fn other(self) -> Mode {
        if self == Mode::Read {
            Mode::Write
        } else {
            Mode::Read
        }
    }
}

impl std::fmt::Display for Mode {
    /// As you see it.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Mode::None => "none",
            Mode::Write => "write",
            Mode::Read => "read",
        })
    }
}

/// A file's text without the whitespace around it, or "" if it can't be read.
pub fn read(path: &Path) -> String {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
        .unwrap_or_default()
}

/// A file holding `text` and a newline, with its directory made first.
pub fn write(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let ended = if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    };
    fs::write(path, ended)?;
    Ok(())
}

/// A branch name as one ref path segment.
///
/// refs/curate/agent/foo and refs/curate/agent can't both exist, and both branch names are legal,
/// so the separator has to go.
pub fn encode(name: &str) -> String {
    name.replace('%', "%25").replace('/', "%2F")
}

pub fn short(reference: &str) -> &str {
    for prefix in ["refs/heads/", "refs/remotes/"] {
        if let Some(rest) = reference.strip_prefix(prefix) {
            return rest;
        }
    }
    reference
}

/// A branch name in running prose, quoted.
///
/// Without this, "HEAD is elsewhere" reads as a sentence about vagueness rather than a sentence
/// about a branch called `elsewhere`.
pub fn named(reference: &str) -> String {
    if reference.is_empty() {
        "a detached HEAD".into()
    } else {
        format!("'{}'", short(reference))
    }
}

/// The first `n` characters of an oid, or all of it if it's shorter.
pub fn abbrev(oid: &str, n: usize) -> &str {
    oid.get(..n).unwrap_or(oid)
}

/// A (working line, clean line, review index) triple, keyed by clean branch.
pub struct Session {
    pub slug: String,
    pub dir: PathBuf,
    pub clean: String,
    pub working: String,
    pub base: String,
    /// Which review this is, as opposed to which clean line it has. A review dropped and started
    /// again on the same branch has the same slug, and isn't the same review. Older reviews have
    /// no id, and their slug stands in.
    pub id: String,
    /// The id of the review this one was copied from, if it was.
    pub copied_from: Option<String>,
}

impl Session {
    pub fn new(repo: &Repo, slug: &str) -> Session {
        let dir = repo.state.join("sessions").join(slug);
        let id = read(&dir.join("id"));
        Session {
            slug: slug.into(),
            clean: read(&dir.join("clean")),
            working: read(&dir.join("working")),
            base: read(&dir.join("base")),
            id: if id.is_empty() { slug.into() } else { id },
            copied_from: Some(read(&dir.join("copied-from"))).filter(|id| !id.is_empty()),
            dir,
        }
    }

    pub fn exists(&self) -> bool {
        self.dir.is_dir()
    }

    pub fn reference(&self) -> String {
        format!("refs/curate/{}", self.slug)
    }

    /// Where `mode`'s index is parked while the other mode has the live one.
    pub fn index(&self, mode: Mode) -> PathBuf {
        debug_assert!(mode != Mode::None);
        self.dir.join(format!("index.{}", mode.on_disk()))
    }

    pub fn fixup_dir(&self) -> PathBuf {
        self.dir.join("fixup")
    }

    pub fn fixup_pending(&self) -> bool {
        self.fixup_dir().is_dir()
    }

    // -- the approved set

    /// Whichever file currently holds the approved set, or None if it's only in the ref. Index
    /// files are a cache, and the ref is the record.
    pub fn approved_index(&self, repo: &Repo, mode: Mode) -> Option<PathBuf> {
        if mode == Mode::Read {
            return Some(repo.gitdir.join("index"));
        }
        let parked = self.index(Mode::Read);
        parked.exists().then_some(parked)
    }

    pub fn approved_tree(&self, repo: &Repo, mode: Mode) -> Option<String> {
        if let Some(index) = self.approved_index(repo, mode) {
            let written = repo.git(["write-tree"]).index(index).run();
            if written.ok() {
                return Some(written.trimmed());
            }
        }
        repo.objects
            .tree(&self.reference())
            .or_else(|| repo.objects.tree(&self.clean))
    }

    /// Put the approved set in a ref, so an index file can be lost freely.
    ///
    /// Only when it has actually changed. Rewriting it with an identical tree would move a ref
    /// for no reason, and callers watch for that.
    pub fn record(&self, repo: &Repo, mode: Mode) -> Result<()> {
        let Some(tree) = self.approved_tree(repo, mode) else {
            return Ok(());
        };
        if repo.objects.tree(&self.reference()).as_ref() == Some(&tree) {
            return Ok(());
        }
        let parents: Vec<String> = repo.objects.rev(&self.clean).into_iter().collect();
        let commit = commit_tree(&repo.runner, &tree, &parents, "approved", &[], false)?;
        repo.git(["update-ref", &self.reference(), &commit]).out()?;
        Ok(())
    }

    /// Rebuild a lost index file from the ref. Costs one re-stat.
    pub fn rebuild(&self, repo: &Repo, mode: Mode) -> Result<()> {
        let path = self.index(mode);
        let source = if mode == Mode::Read && repo.objects.rev(&self.reference()).is_some() {
            self.reference()
        } else if mode == Mode::Read {
            self.clean.clone()
        } else {
            self.working.clone()
        };
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        note(&format!("rebuilding {name} from {source}"));
        let tmp = path.with_extension("rebuilding");
        repo.index_of(&source, &tmp)?;
        // Non-zero is normal.
        repo.git(["update-index", "--refresh", "-q"])
            .index(&tmp)
            .run();
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

pub struct Repo {
    /// Which git runs, and where. Every git curate runs is this one's.
    pub runner: Runner,
    pub gitdir: PathBuf,
    pub state: PathBuf,
    /// What names resolve to. See gitcmd.
    pub objects: Objects,
    /// The remotes, once something has asked for them (see `branches::remotes`).
    pub remotes: OnceLock<Vec<String>>,
}

impl Repo {
    /// The repository curate was started in.
    pub fn new() -> Result<Repo> {
        Repo::with(Runner::from_env()?)
    }

    /// The repository `runner` runs git in.
    pub fn with(runner: Runner) -> Result<Repo> {
        let found = runner.git(["rev-parse", "--absolute-git-dir"]).run();
        if !found.ok() {
            return Err(Refused("not a git repository".into()));
        }
        let gitdir = PathBuf::from(found.trimmed());
        Ok(Repo {
            state: gitdir.join("curate"),
            gitdir,
            objects: Objects::new(&runner),
            remotes: OnceLock::new(),
            runner,
        })
    }

    /// One git, to be run here.
    pub fn git<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) -> Git<'_> {
        self.runner.git(args)
    }

    /// An index file at `path` holding `tree`, with the stat cache filled in wherever it can be.
    ///
    /// `read-tree` alone leaves every entry without stat data, so whatever reads the working tree
    /// next hashes every file in it, which takes seconds in a big repository. Starting from a
    /// copy of the live index and reading with -m keeps the stat data of every entry whose content
    /// `tree` agrees with, so only the files that differ are read.
    pub fn index_of(&self, tree: &str, path: &Path) -> Result<()> {
        let _ = fs::remove_file(path);
        // No live index means no cache to keep.
        let _ = fs::copy(self.gitdir.join("index"), path);
        // -i, since this builds an index file and touches no files, so git mustn't check the
        // working tree either. Without it, every entry `tree` replaces has to match its file. In
        // read mode, where the live index is the clean line and the files the working line's,
        // anything unread fails that, and the whole cache went with it.
        let merged = self.git(["read-tree", "-m", "-i", tree]).index(path).run();
        if !merged.ok() {
            // An unmerged live index can't be read over. Lose the cache, then, and say so.
            let stderr = merged.stderr.trim();
            let said = if stderr.is_empty() {
                "(nothing on stderr)"
            } else {
                stderr
            };
            note(&format!(
                "read-tree -m -i {tree} over a copy of the live index failed, exit {}: {said}; \
                 read without it, so the stat cache is lost",
                merged.code
            ));
            let _ = fs::remove_file(path);
            self.git(["read-tree", tree]).index(path).out()?;
        }
        Ok(())
    }

    /// Refuse a newer layout, migrate an older one. See STATE_VERSION.
    pub fn check_state_version(&self) -> Result<()> {
        if !self.state.is_dir() {
            return Ok(());
        }
        let found = read(&self.state.join("version"));
        let number = (!found.is_empty() && found.chars().all(|c| c.is_ascii_digit()))
            .then(|| found.parse::<u64>().ok())
            .flatten();
        let Some(number) = number else {
            // Every curate that writes state stamps it, from the moment the directory is
            // created. Anything else is malformed, not old.
            let saw = if found.is_empty() {
                "is missing".to_string()
            } else {
                format!("reads {}", python_repr(&found))
            };
            return Err(Refused(format!(
                "this repository's curate state is malformed: .git/curate/version {saw}.\n\
                 Nothing under .git/curate is durable -- your approvals are in refs/curate/*, and \
                 both lines are branches -- so removing that directory starts the review again and \
                 loses only the caches."
            )));
        };
        if number > u64::from(STATE_VERSION) {
            return Err(Refused(format!(
                "this repository's curate state is version {found}, and this curate (v{VERSION}) \
                 understands {STATE_VERSION}.\nUpgrade curate, or `curate drop <branch>` to start over."
            )));
        }
        if number < u64::from(STATE_VERSION) {
            self.migrate(number)?;
        }
        Ok(())
    }

    /// Bring an older layout forward by throwing the caches away.
    fn migrate(&self, found: u64) -> Result<()> {
        for session in self.sessions() {
            for mode in [Mode::Write, Mode::Read] {
                let _ = fs::remove_file(session.index(mode));
            }
        }
        write(&self.state.join("version"), &STATE_VERSION.to_string())?;
        eprintln!(
            "curate: state upgraded from version {found} to {STATE_VERSION}; the index caches will rebuild."
        );
        Ok(())
    }

    // -- global state

    pub fn mode(&self) -> Mode {
        Mode::from_disk(&read(&self.state.join("mode")))
    }

    /// The branch HEAD is on, or None when it's detached.
    pub fn head(&self) -> Option<String> {
        let found = self.git(["symbolic-ref", "-q", "HEAD"]).run();
        found.ok().then(|| found.trimmed())
    }

    /// Whether HEAD is on `branch`.
    pub fn on(&self, branch: &str) -> bool {
        self.head().as_deref() == Some(branch)
    }

    /// Where HEAD is, for a message.
    pub fn here(&self) -> String {
        self.head()
            .map_or_else(|| "a detached HEAD".into(), |head| named(&head))
    }

    pub fn session(&self) -> Option<Session> {
        let slug = read(&self.state.join("active"));
        if slug.is_empty() {
            return None;
        }
        let session = Session::new(self, &slug);
        session.exists().then_some(session)
    }

    pub fn sessions(&self) -> Vec<Session> {
        let Ok(entries) = fs::read_dir(self.state.join("sessions")) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.iter().map(|name| Session::new(self, name)).collect()
    }

    /// Every review's clean line: the branches only curate writes to. What a review records,
    /// never what a branch happens to be called.
    pub fn clean_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.sessions().into_iter().map(|s| s.clean).collect();
        lines.sort();
        lines.dedup();
        lines
    }

    /// The review is over. Its state and its record of approvals go, and it's no longer the one
    /// you're in. Its branches are the caller's.
    pub fn forget(&self, session: &Session) -> Result<()> {
        let active = self.session();
        let _ = fs::remove_dir_all(&session.dir);
        self.git(["update-ref", "-d", &session.reference()]).run();
        if active.is_some_and(|active| active.slug == session.slug) {
            self.leave()?;
        }
        Ok(())
    }

    /// No review is the one you're in, and so there's no mode.
    pub fn leave(&self) -> Result<()> {
        write(&self.state.join("version"), &STATE_VERSION.to_string())?;
        write(&self.state.join("mode"), Mode::None.on_disk())?;
        write(&self.state.join("active"), "")
    }

    /// Three writes, deliberately not made atomic.
    ///
    /// A crash between them leaves a mode and an active session that disagree with each other.
    /// Nothing believes them. Every command compares the recorded mode against HEAD before
    /// touching anything, fails that comparison, and re-anchors on HEAD, which is the one thing
    /// here that git keeps honest. The `torn_write` tests in tests/guardrails.rs drive both halves.
    ///
    /// Considered and declined: one file written through a temporary and renamed. It would
    /// prevent nothing observable, because the check that makes a torn write survivable has to
    /// exist anyway, since git moves HEAD out from under a review and no amount of atomicity here
    /// changes that. Worth revisiting the moment anything goes under .git/curate that can't be
    /// re-derived from HEAD or rebuilt from a ref. Until then there's nothing for it to protect.
    pub fn set_state(&self, mode: Mode, session: &Session) -> Result<()> {
        write(&self.state.join("version"), &STATE_VERSION.to_string())?;
        write(&self.state.join("mode"), mode.on_disk())?;
        write(&self.state.join("active"), &session.slug)
    }

    // -- the invariant

    pub fn expected_head(&self, session: Option<&Session>, mode: Mode) -> Option<String> {
        let session = session?;
        Some(if mode == Mode::Read {
            session.clean.clone()
        } else {
            session.working.clone()
        })
    }

    /// HEAD is the branch the recorded mode says it should be.
    ///
    /// The one check that converts silent loss of the approved set into an error. It costs one
    /// symbolic-ref.
    pub fn consistent(&self) -> bool {
        let session = self.session();
        match self.expected_head(session.as_ref(), self.mode()) {
            None => true,
            Some(expected) => self.on(&expected),
        }
    }

    pub fn require_consistent(&self) -> Result<()> {
        // Resolved once rather than re-read per line. The session that failed the check has to be
        // the one named in the message.
        let Some(session) = self.session() else {
            return Ok(());
        };
        let mode = self.mode();
        let expected = self.expected_head(Some(&session), mode).unwrap_or_default();
        if self.on(&expected) {
            return Ok(());
        }
        Err(Refused(format!(
            "{} mode expects HEAD to be {}, but HEAD is {}.\n\
             Something moved it out from under the review. Nothing has been touched, and your \
             approvals are safe in {}.\n\
             To get back:  git switch {} && curate read",
            mode,
            named(&expected),
            self.here(),
            session.reference(),
            short(&session.working)
        )))
    }

    /// Anchor on HEAD, which is the one thing here git keeps honest.
    ///
    /// Whichever review HEAD names is the review, and which of its two branches it names is the
    /// mode. That covers both being moved out from under a review and coming back to one
    /// afterwards, so a branch is never a place curate refuses to work.
    ///
    /// The checkout itself is survivable, but renaming an index file blindly afterwards isn't. So
    /// this throws away whatever index file HEAD's own mode makes stale.
    pub fn recover(&self) -> Result<()> {
        let active = self.session();
        let mode = self.mode();
        let expected = self.expected_head(active.as_ref(), mode);
        if active.is_some() && expected.as_ref().is_none_or(|expected| self.on(expected)) {
            return Ok(());
        }
        for session in self.sessions() {
            let mode = if self.on(&session.clean) {
                Mode::Read
            } else if self.on(&session.working) {
                Mode::Write
            } else {
                continue;
            };
            let other = mode.other();
            // The live index belongs to HEAD's branch now. The parked file for that same mode is a
            // leftover from before the yank.
            let _ = fs::remove_file(session.index(mode));
            if !session.index(other).exists() {
                session.rebuild(self, other)?;
            }
            // Silently, whatever was active before. HEAD arriving on a review's branch is how you
            // get back to one, and git switch is how you move between them.
            return self.set_state(mode, &session);
        }
        if let Some(active) = active {
            // HEAD names no review at all. In write mode that's an ordinary branch switch, and
            // the approved set stayed parked in index.review and in the ref. In read mode, git
            // has already rewritten the live index for HEAD's branch, but what it held is in the
            // ref, so park a copy of that. Either way, stand down.
            if mode == Mode::Read {
                let _ = fs::remove_file(active.index(Mode::Read));
                active.rebuild(self, Mode::Read)?;
            }
            self.leave()?;
        }
        Ok(())
    }
}

/// A string as Python's repr shows it, for messages the Python curate wrote that way.
pub fn python_repr(text: &str) -> String {
    if text.contains('\'') && !text.contains('"') {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}
