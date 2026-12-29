//! The TUI: `bottle` alone. It has two views. A repo's, where `bottle`
//! starts in a repo, has what its threads propose to its shared notes (review.rs), its shared
//! notes, its threads' own, and the notes its deleted threads left. The global view, where it
//! starts elsewhere and `-` goes up to, has the global notes and what threads propose to them, then
//! every repo, each marked with what waits in it and the one you're in, to go into. A repo's view
//! shows too when something waits in the global notes.
//!
//! Enter only moves between views. A proposal is reviewed one of two ways. Its diff (`d`): git's, paged, then asked
//! whether to accept it, which is curate's review of it, all of it staged, and integrated. Or
//! curate (`c`): the review begun, and a shell in the store to carry it on with your own tools,
//! the TUI back when you leave it. Nothing is accepted that wasn't read.
//!
//! The notes deleted threads left are listed to read, then delete (`D`), their thread's name typed
//! first: what's worth keeping of them is copied out by hand. Any notes listed open in Obsidian
//! (`x`, as netrw opens a file with the system's app), or in a shell there (`!`). `R` renames a
//! thread, as netrw renames a file. On a thread's branch, `c` reviews it in curate, in its repo,
//! and `D` deletes it. `/` searches, and `n` and `N` find again. Moving is vim's: `j` and `k`, `gg`
//! and `G`, `{` and `}` by section, as by paragraph, and Ctrl-d, Ctrl-u, Ctrl-f, and Ctrl-b by page.
//!
//! What it does with a key, and what it draws, are Tui's, testable without a terminal: drawn to
//! ratatui's TestBackend there, as to the terminal here.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Stdout, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};
use ratatui::{Frame, Terminal};

use bottle_formats::listing::short_size;

use bottle_engine::Engine;
use bottle_engine::bottles::State;
use bottle_engine::lanes::{Lane, Place, Refs};
use bottle_engine::repos::{self, Repo};
use bottle_engine::review::{self, Proposal};
use bottle_engine::sizes::{Size, Walk};
use bottle_engine::threads::disks::Usage;
use bottle_engine::threads::listing::Listed;
use bottle_engine::units::{ago, human_size};
use bottle_engine::{git, obsidian, threads};

use super::thread_commands::{archive_asking, claude, delete_asking, interactive};
use super::{Outcome, prompt};

/// `bottle` alone: the TUI, in the repo's view in a repo, else the global. Without a terminal, that
/// view listed.
pub(super) fn main(engine: &Engine) -> Outcome {
    let repo = repos::current(None).ok();
    if interactive() {
        run(engine, repo.as_ref())?;
    } else {
        let view = View::starting(repo.as_ref());
        // Printed once: its sizes walked now.
        let mut items = items(engine, &view, repo.as_ref())?;
        walk_all(&mut items);
        print!("{}", listing(&items));
    }
    Ok(0)
}

/// A cell of a table's row.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// What `/` searches.
    Text(String),
    /// Shown, not searched: a size and how old it is.
    Quiet(String),
    /// A size, not searched, which may be still to come.
    Size(Size),
}

impl Cell {
    fn shown(&self) -> String {
        match self {
            Cell::Text(t) | Cell::Quiet(t) => t.clone(),
            Cell::Size(s) => s.shown(),
        }
    }
}

impl From<&str> for Cell {
    fn from(text: &str) -> Cell {
        Cell::Text(text.into())
    }
}

/// What a row's cells say to `/`: its text, not its sizes.
fn searched(cells: &[Cell]) -> String {
    cells
        .iter()
        .filter_map(|c| match c {
            Cell::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The sizes still to come in `items`, in their order, each once.
pub fn pending(items: &[Item]) -> Vec<Walk> {
    let mut walks: Vec<Walk> = Vec::new();
    for item in items {
        let sizes: Vec<&Size> = match item {
            Item::Open { columns, .. } | Item::Thread { columns, .. } => columns
                .iter()
                .filter_map(|c| match c {
                    Cell::Size(s) => Some(s),
                    _ => None,
                })
                .collect(),
            Item::Branch(b) => vec![&b.size],
            Item::Remnant(r) => vec![&r.size],
            _ => Vec::new(),
        };
        for size in sizes {
            if let Size::Pending(walk) = size
                && !walks.contains(walk)
            {
                walks.push(walk.clone());
            }
        }
    }
    walks
}

/// `items` with the size `walk` came to wherever it was still to come.
pub fn walked(items: &mut [Item], walk: &Walk, size: Option<u64>) {
    let fill = |s: &mut Size| {
        if matches!(s, Size::Pending(w) if w == walk) {
            *s = Size::Known(size);
        }
    };
    for item in items {
        match item {
            Item::Open { columns, .. } | Item::Thread { columns, .. } => {
                for cell in columns {
                    if let Cell::Size(s) = cell {
                        fill(s);
                    }
                }
            }
            Item::Branch(b) => fill(&mut b.size),
            Item::Remnant(r) => fill(&mut r.size),
            _ => {}
        }
    }
}

/// `items` with every size known: walked now, one after another, for a listing that's printed
/// once.
pub fn walk_all(items: &mut [Item]) {
    for walk in pending(items) {
        let size = walk.size();
        walked(items, &walk, size);
    }
}

/// A row of the TUI.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Heading(String),
    /// A heading of a part of the view apart from what's above it, with a blank line before it
    /// as a table has: what deleted threads left, what's left over.
    Part(String),
    /// Said, not chosen: "nothing to review".
    Note(String),
    Proposal(Proposal),
    /// Notes a deleted thread left.
    Left(Left),
    /// Notes to open in Obsidian.
    Open {
        label: String,
        path: PathBuf,
        columns: Vec<Cell>,
        /// What waits there, beside it: "no proposals".
        note: String,
    },
    /// A thread's row in its repo's view, in a table with `columns` (thread_columns),
    /// to go into. Its notes, if it has any, are at `path`.
    Thread {
        repo: Repo,
        name: String,
        path: Option<PathBuf>,
        columns: Vec<Cell>,
        state: ThreadIs,
    },
    /// Another view: up a level, or a repo's from the global. `note` says what waits there, and
    /// whether it's the repo you're in.
    Go {
        view: View,
        label: String,
        note: String,
    },
    /// A table's header, which starts its section, the blank line before it all that sets it apart
    /// on screen: `title` is what a listing calls it ("Threads").
    Table {
        title: String,
        header: Vec<String>,
    },
    /// A branch of a thread's, in its lane.
    Branch(Branch),
    /// Something of a thread's in the repo beside its lanes, or left of one that isn't.
    Remnant(Remnant),
    /// A version of the branch above it, shown while it's unfolded.
    Version(Version),
}

/// What a thread is, as far as its row's keys go.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ThreadIs {
    Running,
    /// Paused, stopped, or missing.
    Down,
    /// Put away (threads/archive.rs): to look at, delete, or bring back.
    Archived,
}

/// What a Remnant is.
#[derive(Debug, Clone, PartialEq)]
pub enum Leftover {
    /// A branch of yours of a thread's branch.
    Branch(bottle_engine::remnants::Local),
    /// curate's review of one.
    Review(bottle_engine::remnants::Review),
    /// A dropped review's clean line.
    Dropped(bottle_engine::remnants::Local),
}

/// Something of a thread's in the repo beside its lanes: what it is, what to call it, and the
/// size of what deleting it frees.
#[derive(Debug, Clone, PartialEq)]
pub struct Remnant {
    /// The repo it's in.
    pub repo: PathBuf,
    pub what: Leftover,
    pub label: String,
    pub note: String,
    pub size: Size,
}

impl Item {
    fn choosable(&self) -> bool {
        matches!(
            self,
            Item::Proposal(_)
                | Item::Left(_)
                | Item::Open { .. }
                | Item::Thread { .. }
                | Item::Go { .. }
                | Item::Branch(_)
                | Item::Remnant(_)
        )
    }

    /// What a search looks in: the row's words.
    fn text(&self) -> String {
        match self {
            Item::Heading(t) | Item::Part(t) | Item::Note(t) => t.clone(),
            Item::Proposal(p) => format!("{} {} {}", p.store.label, p.thread, p.branch),
            Item::Left(l) => format!("{} {}", l.repo.name, l.thread),
            Item::Open { label, columns, .. }
            | Item::Thread {
                name: label,
                columns,
                ..
            } => format!("{label} {}", searched(columns)),
            Item::Go { label, note, .. } => format!("{label} {note}"),
            Item::Table { title, header } => format!("{title} {}", header.join(" ")),
            Item::Branch(b) => {
                let review = if b.review { "review" } else { "" };
                let from = b.from.as_ref().map_or("", |f| f.label.as_str());
                format!(
                    "{from} {} {} {} {review} {}",
                    b.name,
                    b.lanes,
                    b.local.join(" "),
                    b.subject
                )
            }
            Item::Remnant(r) => format!("{} {}", r.label, r.note),
            Item::Version(v) => format!("{} {}", v.n, v.subject),
        }
    }

    /// The notes it has to open, or a shell in.
    fn notes(&self) -> Option<&Path> {
        match self {
            Item::Proposal(p) => Some(&p.store.path),
            Item::Left(left) => Some(&left.path),
            Item::Open { path, .. } => Some(path),
            Item::Thread { path, .. } => path.as_deref(),
            _ => None,
        }
    }
}

/// A branch in a thread's lanes: its name, and when and what its last commit was.
#[derive(Debug, Clone, PartialEq)]
pub struct Branch {
    /// The lane it's in, and its repo: the thread's own, or another the thread works in.
    pub place: Place,
    /// Whose it is, in the view of a repo that thread isn't of. None in a thread's view.
    pub from: Option<Theirs>,
    pub name: String,
    pub subject: String,
    /// In seconds since the epoch.
    pub when: Option<f64>,
    /// In the out lane, the agent's: what `c` reviews and `D` deletes.
    pub out: bool,
    /// Which lanes have it and how they differ: "agent", "user", "both", "agent 2 ahead",
    /// "agent 1 behind", "diverged 2/1" (agent's/user's), or "unrelated".
    pub lanes: String,
    /// Your own branches at one of its heads, with "@agent" or "@user" when the lanes differ.
    pub local: Vec<String>,
    /// Whether curate has a review of it, which D drops.
    pub review: bool,
    /// What only it holds, on disk: what deleting it would free.
    pub size: Size,
    /// What the agent's was before each push that rewrote or deleted it, oldest first.
    pub versions: Vec<Version>,
}

impl Branch {
    /// Whether D deletes it: the agent's, or what the agent kept of one it deleted. Not one only
    /// yours, which is yours to delete.
    fn agents(&self) -> bool {
        self.out || !self.versions.is_empty()
    }

    /// Which it is: its name may be another's too, in another repo's lane.
    fn key(&self) -> BranchKey {
        (self.place.clone(), self.name.clone())
    }
}

/// A thread of another repo: what to call it, `<repo>/<thread>`, and it, if bottle knows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Theirs {
    pub label: String,
    pub thread: Option<(Repo, String)>,
}

/// A branch by its lane and its name.
type BranchKey = (Place, String);

/// What a branch of the agent's was before a push that rewrote or deleted it (lanes.rs).
#[derive(Debug, Clone, PartialEq)]
pub struct Version {
    pub branch: String,
    pub n: u64,
    pub commit: String,
    /// In seconds since the epoch.
    pub when: Option<f64>,
    pub subject: String,
}

impl Branch {
    /// One with only a name and a subject, in the agent's lane.
    #[cfg(test)]
    fn named(name: &str, subject: &str) -> Branch {
        Branch {
            place: Place {
                repo: "/r".into(),
                lane: Lane::of("t"),
            },
            from: None,
            name: name.into(),
            subject: subject.into(),
            when: None,
            out: true,
            lanes: "agent".into(),
            local: Vec::new(),
            review: false,
            size: Size::Known(None),
            versions: Vec::new(),
        }
    }
}

/// What the TUI shows: the global notes and every repo, one repo's notes and threads, or one
/// thread's branches.
#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Global,
    Repo(Repo),
    Thread(Repo, String),
}

impl View {
    /// Where `bottle` starts: in the repo it's run in, else the global view.
    pub fn starting(current: Option<&Repo>) -> View {
        current.map_or(View::Global, |repo| View::Repo(repo.clone()))
    }

    /// The view above it, if there's one.
    pub fn up(&self) -> Option<View> {
        match self {
            View::Global => None,
            View::Repo(_) => Some(View::Global),
            View::Thread(repo, _) => Some(View::Repo(repo.clone())),
        }
    }

    /// The TUI's title.
    pub fn title(&self) -> String {
        match self {
            View::Global => "global".into(),
            View::Repo(repo) => repo.name.clone(),
            View::Thread(repo, thread) => format!("{} · {thread}", repo.name),
        }
    }
}

/// The notes a deleted thread left, and enough of what's in them to tell whether to read them.
#[derive(Debug, Clone, PartialEq)]
pub struct Left {
    pub repo: Repo,
    pub thread: String,
    pub path: PathBuf,
    /// The files in them, beside git's and Obsidian's.
    pub files: usize,
    /// When they were last committed to, in seconds since the epoch.
    pub written: Option<f64>,
}

impl Left {
    fn found(repo: &Repo, thread: String, path: PathBuf) -> Left {
        let files = git::git(&["ls-files"], Some(&path))
            .unwrap_or_default()
            .lines()
            .filter(|f| !f.starts_with('.'))
            .count();
        let written = git::git(&["log", "-1", "--format=%ct", "--all"], Some(&path))
            .ok()
            .and_then(|t| t.parse().ok());
        Left {
            repo: repo.clone(),
            thread,
            path,
            files,
            written,
        }
    }

    /// What's in them, in a few words.
    fn summary(&self) -> String {
        let files = format!(
            "{} file{}",
            self.files,
            if self.files == 1 { "" } else { "s" }
        );
        match self.written {
            Some(when) => format!("{files}, last written {}", ago(when)),
            None => files,
        }
    }
}

/// What a key asks for, beyond moving.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Nothing,
    Leave,
    Diff(Proposal),
    Review(Proposal),
    Open(PathBuf),
    Delete(Left),
    /// Your shell moved to the notes there, once bottle's gone.
    Cd(PathBuf),
    Go(View),
    /// A thread renamed, as `bottle rename`: the repo, and the thread.
    Rename(Repo, String),
    /// A branch deleted from the thread's lane, the thread being the view's.
    DeleteBranch(Place, String),
    /// Something of a thread's beside its lanes deleted, in the view's repo.
    DeleteRemnant(PathBuf, Leftover),
    /// A branch of the view's thread reviewed in curate, in its repo.
    ReviewBranch(Place, String),
    /// Claude attached to, in a thread, as `bottle claude`: the repo, and the thread.
    Claude(Repo, String),
    /// A proposal deleted from its thread's lane, unaccepted.
    DeleteProposal(Proposal),
    /// A thread deleted, archived or not, as `bottle delete`: the repo, and the thread.
    DeleteThread(Repo, String),
    /// A thread archived, as `bottle archive`, paused first if you agree.
    Archive(Repo, String),
    /// An archived thread brought back, as `bottle unarchive`.
    Unarchive(Repo, String),
    /// A thread paused, as `bottle pause`; one that's paused or stopped resumed instead, Claude
    /// started in it, not attached to.
    Pause(Repo, String),
    /// A running thread stopped, as `bottle stop`.
    Stop(Repo, String),
}

/// What's in `view`. `current` is the repo `bottle` was run in, if any.
pub fn items(engine: &Engine, view: &View, current: Option<&Repo>) -> Result<Vec<Item>, String> {
    match view {
        View::Global => global_items(current),
        View::Repo(repo) => repo_items(engine, repo),
        View::Thread(repo, thread) => thread_items(repo, thread),
    }
}

/// How many, of what: "1 proposal", "2 proposals".
fn count(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Somewhere threads leave you things to review, a view's to show: each view lists its own
/// (sources), and what one says waits in a repo is counted from the same list.
enum Source {
    /// A shared store of notes, and what to call it. It's shown whether or not anything waits, as
    /// opening it is what makes it.
    Notes(&'static str, review::Store),
    /// A repo, for other repos' threads that work in it. It's shown only while something waits. Its
    /// own threads' branches are in their views.
    Work(PathBuf),
}

/// What a repo has for threads to leave things in, in the order its view shows them.
fn sources(repo: &Repo) -> Vec<Source> {
    vec![
        Source::Notes("shared notes", review::repo_store(repo)),
        Source::Work(repo.path.clone()),
    ]
}

impl Source {
    /// How much waits in it, in words: "2 proposals to review", or nothing.
    fn note(&self) -> Result<Option<String>, String> {
        let (n, what) = match self {
            Source::Notes(_, store) => (store.waiting()?.len(), ("proposal", "proposals")),
            Source::Work(repo) => {
                let waiting = others_waiting(repo)?;
                let n = waiting.iter().map(|w| w.branches.len()).sum();
                (n, ("branch", "branches"))
            }
        };
        Ok(match n {
            0 => None,
            1 => Some(format!("1 {} to review", what.0)),
            _ => Some(format!("{n} {} to review", what.1)),
        })
    }

    /// Its rows: what it is, and what waits there.
    fn items(&self) -> Result<Vec<Item>, String> {
        match self {
            Source::Notes(label, store) => store_items(label, store),
            Source::Work(repo) => others_items(repo),
        }
    }
}

/// What waits in each of `sources`, all asked at once.
fn notes_of(sources: &[Source]) -> Result<Vec<String>, String> {
    let said: Result<Vec<Option<String>>, String> = std::thread::scope(|scope| {
        let running: Vec<_> = sources.iter().map(|s| scope.spawn(|| s.note())).collect();
        running.into_iter().map(|r| r.join().unwrap()).collect()
    });
    Ok(said?.into_iter().flatten().collect())
}

/// A shared store under `heading`: the notes, then what's proposed to them, or that nothing is.
fn store_items(label: &str, store: &review::Store) -> Result<Vec<Item>, String> {
    let waiting = store.waiting()?;
    let note = match waiting.len() {
        0 => "no proposals".to_string(),
        n => format!("{} to review", count(n, "proposal")),
    };
    let mut items = vec![Item::Open {
        label: label.into(),
        path: store.path.clone(),
        columns: Vec::new(),
        note,
    }];
    items.extend(waiting.into_iter().map(Item::Proposal));
    Ok(items)
}

/// The way up from `view`, saying what waits there.
fn way_up(view: &View, label: String, note: String) -> Item {
    Item::Go {
        view: view.up().unwrap(),
        label,
        note,
    }
}

/// The global view: the global notes and what threads propose to them, then every repo to go
/// into.
fn global_items(current: Option<&Repo>) -> Result<Vec<Item>, String> {
    let mut items = Source::Notes("global notes", review::global_store()).items()?;
    let mut repos: Vec<Repo> = current.into_iter().cloned().collect();
    repos.extend(repos::known().into_iter().filter(|r| Some(r) != current));
    // What waits in each, a few processes a repo, so all at once.
    let waiting: Vec<_> = std::thread::scope(|scope| {
        let running: Vec<_> = repos
            .iter()
            .map(|repo| scope.spawn(|| notes_of(&sources(repo))))
            .collect();
        running.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let mut rows = Vec::new();
    for (repo, waiting) in repos.into_iter().zip(waiting) {
        let left = threads::left_notes(&repo);
        let mut note = Vec::new();
        if Some(&repo) == current {
            note.push("[current directory]".to_string());
        }
        note.extend(waiting?);
        if !left.is_empty() {
            note.push(format!("{} left by deleted threads", left.len()));
        }
        rows.push(Item::Go {
            label: repo.name.clone(),
            view: View::Repo(repo),
            note: note.join(", "),
        });
    }
    if !rows.is_empty() {
        items.push(Item::Heading("Repos".into()));
        items.extend(rows);
    }
    Ok(items)
}

/// A repo's view: up to the global, its shared notes and what its threads propose to them, what
/// other repos' threads have for it, its threads to go into, what its deleted threads left, and its archived threads.
fn repo_items(engine: &Engine, repo: &Repo) -> Result<Vec<Item>, String> {
    let view = View::Repo(repo.clone());
    use bottle_engine::timing::span;
    // What it reads, all at once: none of it waits on the rest. The threads' table here, as it
    // asks the engine, which stays on this thread.
    let (waiting, shown, listed, refs, left, archived, remnants) = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            span("global notes' proposals", || {
                Source::Notes("global notes", review::global_store()).note()
            })
        });
        let shown: Vec<_> = sources(repo)
            .into_iter()
            .map(|source| scope.spawn(move || span("what waits here", || source.items())))
            .collect();
        let refs = scope.spawn(|| span("refs", || Refs::read(&repo.path)));
        let left = scope.spawn(|| span("deleted threads' notes", || threads::left_notes(repo)));
        let archived = scope.spawn(|| span("archived threads", || threads::archived(repo)));
        let remnants = scope.spawn(|| {
            span("branches and reviews", || {
                bottle_engine::remnants::Remnants::read(&repo.path)
            })
        });
        let listed = span("threads' table", || threads::listed(engine, repo));
        (
            waiting.join().unwrap(),
            shown
                .into_iter()
                .map(|s| s.join().unwrap())
                .collect::<Result<Vec<_>, _>>(),
            listed,
            refs.join().unwrap().ok(),
            left.join().unwrap(),
            archived.join().unwrap(),
            remnants.join().unwrap(),
        )
    });
    let (listed, archived) = (listed?, archived?);
    // What's left of threads there are no more: every thread there is keeps its own, archived
    // ones too.
    let mut names: Vec<String> = listed.iter().map(|t| t.name.clone()).collect();
    names.extend(archived.iter().map(|t| t.name.clone()));
    let lanes = refs.as_ref().map(|r| r.lanes()).unwrap_or_default();
    let remnants = remnants?;
    // Other repos' threads that work in this one keep theirs too.
    names.extend(threads::of_other_repos(repo, remnants.threads()));
    let remnants = remnants.left_over(&names, &lanes);
    let held = Held::read(repo, refs, threads::all(repo)?.iter().chain(&archived));
    // Each thread's notes' size, to come: a few milliseconds each, which add up.
    let notes_size = |path: &Path| Size::Pending(Walk::Dir(path.to_path_buf()));
    let mut items = vec![way_up(
        &view,
        "global notes".into(),
        waiting?.unwrap_or_default(),
    )];
    items.extend(shown?.into_iter().flatten());
    if !listed.is_empty() {
        // Their disks only if a thread has one.
        let disks = listed.iter().any(|t| t.disks.is_some());
        items.push(Item::Table {
            title: "Threads".into(),
            header: thread_header(disks),
        });
        items.extend(listed.into_iter().map(|thread| {
            let notes = threads::notes_dir(repo, &thread.name);
            Item::Thread {
                repo: repo.clone(),
                columns: thread_columns(
                    &thread,
                    held.size(&thread.name),
                    notes_size(&notes),
                    disks,
                ),
                path: Some(notes),
                state: match thread.state {
                    State::Running => ThreadIs::Running,
                    _ => ThreadIs::Down,
                },
                name: thread.name,
            }
        }));
    }
    let left: Vec<Item> = left
        .into_iter()
        .map(|(thread, path)| Item::Left(Left::found(repo, thread, path)))
        .collect();
    if !left.is_empty() {
        items.push(Item::Part("Left by deleted threads".into()));
        items.extend(left);
    }
    if !remnants.is_empty() {
        items.push(Item::Part("Left over".into()));
        items.extend(remnant_items(&repo.path, &remnants, true));
    }
    // Last, out of the way.
    if !archived.is_empty() {
        // A table: the size of the snapshot it keeps, of what only it holds in git (still to
        // come), and of its notes.
        items.push(Item::Table {
            title: "Archived".into(),
            header: ["ARCHIVED", "SNAPSHOT", "GIT", "NOTES", "SINCE"]
                .map(String::from)
                .to_vec(),
        });
        for thread in archived {
            let when = thread.archived.as_ref().map_or(0.0, |a| a.when);
            let path = threads::notes_dir(repo, &thread.name);
            let git = held.size(&thread.name);
            let columns = vec![
                Cell::Size(Size::Known(threads::snapshot_size(repo, &thread))),
                Cell::Size(git),
                Cell::Size(notes_size(&path)),
                Cell::Text(ago(when)),
            ];
            items.push(Item::Thread {
                state: ThreadIs::Archived,
                repo: repo.clone(),
                name: thread.name,
                path: path.join(".git").exists().then_some(path),
                columns,
            });
        }
    }
    Ok(items)
}

/// The header of a repo's threads' table: who, how lately, and how it is first, and where it runs
/// last. A snapshot has two columns, its age then its size, and the second's header is blank.
fn thread_header(disks: bool) -> Vec<String> {
    let mut header = vec![
        "THREAD", "ACTIVE", "STATE", "SNAPSHOT", "", "GIT", "NOTES", "RUNNER", "SIDECAR",
    ];
    if disks {
        header.insert(7, "DISK");
    }
    header.into_iter().map(String::from).collect()
}

/// A thread's row under thread_header, after its name: `git` is the size of what only it holds in
/// git, and `notes` its notes'.
fn thread_columns(thread: &Listed, git: Size, notes: Size, disks: bool) -> Vec<Cell> {
    let used = |u: &Usage| {
        let used = u.used.map_or("?".into(), short_size);
        format!("{used}/{}G", u.size_gib)
    };
    let (taken, size) = match &thread.snapshot {
        Some(s) => (ago(s.taken), human_size(s.size)),
        None => ("-".into(), String::new()),
    };
    let mut columns = vec![
        Cell::Text(ago(thread.active)),
        Cell::Text(thread.state.to_string()),
        Cell::Text(taken),
        Cell::Quiet(size),
        Cell::Size(git),
        Cell::Size(notes),
    ];
    if disks {
        columns.push(Cell::Text(thread.disks.as_ref().map_or("-".into(), used)));
    }
    columns.push(Cell::Text(thread.runner.clone()));
    // Its sidecar's runner, how it is, and its disks, if it has any.
    columns.push(Cell::Text(match &thread.sidecar {
        None => "-".into(),
        Some(sidecar) => {
            let mut said = sidecar.runner.clone().unwrap_or_else(|| "none".into());
            if let Some(state) = sidecar.state {
                said.push_str(&format!(" ({state})"));
            }
            if let Some(disks) = &sidecar.disks {
                said.push_str(&format!(" {}", used(disks)));
            }
            said
        }
    }));
    columns
}

/// What's needed to tell what each of a repo's threads holds in git, in every repo it works in: where
/// each has a lane, and those repos' refs.
struct Held {
    places: BTreeMap<String, Vec<Place>>,
    refs: BTreeMap<PathBuf, Refs>,
}

impl Held {
    /// For `threads` of `repo`, whose own refs are `refs` if they could be read.
    fn read<'a>(
        repo: &Repo,
        refs: Option<Refs>,
        threads: impl Iterator<Item = &'a threads::Thread>,
    ) -> Held {
        let places: BTreeMap<String, Vec<Place>> = threads
            .map(|t| (t.name.clone(), threads::places(repo, t)))
            .collect();
        let mut others: Vec<&PathBuf> = places.values().flatten().map(|p| &p.repo).collect();
        others.retain(|path| **path != repo.path);
        others.sort();
        others.dedup();
        let mut all: BTreeMap<PathBuf, Refs> = std::thread::scope(|scope| {
            let running: Vec<_> = others
                .iter()
                .map(|path| scope.spawn(|| Refs::read(path)))
                .collect();
            others
                .iter()
                .zip(running)
                .filter_map(|(path, r)| Some(((*path).clone(), r.join().unwrap().ok()?)))
                .collect()
        });
        all.extend(refs.map(|r| (repo.path.clone(), r)));
        Held { places, refs: all }
    }

    /// The size of what `thread` holds, to come; none if a repo of its couldn't be read.
    fn size(&self, thread: &str) -> Size {
        let places = self.places.get(thread).map_or(&[][..], Vec::as_slice);
        let walks: Option<Vec<Walk>> = places
            .iter()
            .map(|p| Some(self.refs.get(&p.repo)?.walk(&p.repo, &p.lane)))
            .collect();
        match walks {
            Some(walks) if !walks.is_empty() => Size::Pending(Walk::All(walks)),
            _ => Size::Known(None),
        }
    }
}

/// The branch `name` of the lane at `place`, at `out` in the agent's and `in_` in yours, as the
/// thread view shows it.
fn lane_branch(
    place: &Place,
    name: &str,
    (out, in_): (Option<&String>, Option<&String>),
    versions: Vec<Version>,
    local: &std::collections::BTreeMap<String, Vec<(String, String)>>,
    of: &bottle_engine::remnants::Remnants,
) -> Branch {
    let path = Some(place.repo.as_path());
    // The agent's, yours, or, the agent having deleted it, what it was last.
    let last = versions.last().map(|v| &v.commit);
    let head = out.or(in_).or(last).expect("in a lane, or a version");
    let said = git::git(&["log", "-1", "--format=%ct %s", head], path).unwrap_or_default();
    let (when, subject) = said.split_once(' ').unwrap_or((&said, ""));
    let lanes = match (out, in_) {
        (None, None) => "agent deleted it".to_string(),
        (Some(_), None) => "agent".to_string(),
        (None, _) if last.is_some() => "user, agent deleted it".to_string(),
        (None, _) => "user".to_string(),
        (Some(o), Some(i)) if o == i => "both".to_string(),
        (Some(o), Some(i)) => {
            if !git::succeeds(&["merge-base", o, i], path) {
                "unrelated".to_string()
            } else {
                let counted = git::git(
                    &["rev-list", "--left-right", "--count", &format!("{o}...{i}")],
                    path,
                )
                .unwrap_or_default();
                let mut n = counted.split_whitespace();
                let (ahead, behind) = (n.next().unwrap_or("?"), n.next().unwrap_or("?"));
                match (ahead, behind) {
                    (a, "0") => format!("agent {a} ahead"),
                    ("0", b) => format!("agent {b} behind"),
                    (a, b) => format!("diverged {a}/{b}"),
                }
            }
        }
    };
    // Yours at its heads, marked by which when the lanes differ.
    let mut at = Vec::new();
    let differ = matches!((out, in_), (Some(o), Some(i)) if o != i);
    for (head, lane) in [(out, "agent"), (in_, "user")] {
        let Some(head) = head else { continue };
        if lane == "user" && !differ && out.is_some() {
            continue;
        }
        for (mine, _) in local.get(head).into_iter().flatten() {
            at.push(if differ {
                format!("{mine}@{lane}")
            } else {
                mine.clone()
            });
        }
    }
    // And yours of it that aren't at either, by how they are from the agent's (yours if it
    // hasn't one): what D leaves, if they're further on.
    for mine in of
        .locals
        .iter()
        .filter(|l| l.of.as_ref().is_some_and(|o| o.branch == name))
        .filter(|l| Some(&l.commit) != out && Some(&l.commit) != in_)
    {
        let count = |range: String| {
            git::git(&["rev-list", "--count", &range], path)
                .ok()
                .and_then(|n| n.trim().parse::<usize>().ok())
                .unwrap_or(0)
        };
        let (behind, ahead) = (
            count(format!("{}..{head}", mine.commit)),
            count(format!("{head}..{}", mine.commit)),
        );
        at.push(match (behind, ahead) {
            (n, 0) => format!("{} behind {n}", mine.name),
            (0, n) => format!("{} moved on {n}", mine.name),
            _ => format!("{} diverged", mine.name),
        });
    }
    // What D deletes, its size what that frees.
    let numbered: Vec<(u64, String)> = versions.iter().map(|v| (v.n, v.commit.clone())).collect();
    let plan = threads::Plan::new(
        place,
        name,
        out.map(String::as_str),
        in_.map(String::as_str),
        &numbered,
        of,
    );
    Branch {
        place: place.clone(),
        from: None,
        name: name.to_string(),
        subject: subject.to_string(),
        when: when.parse().ok(),
        out: out.is_some(),
        lanes,
        local: at,
        review: plan.review.is_some(),
        size: Size::Pending(plan.walk(place)),
        versions,
    }
}

/// What a thread of another repo has waiting in a repo: where, whose, and which branches.
struct Waiting {
    place: Place,
    from: Theirs,
    branches: Vec<String>,
}

/// What threads of other repos have waiting in the repo at `repo`: their agents' branches with
/// something its main hasn't, as a shared store's proposals are. The rest of what's theirs here is
/// in their own views.
fn others_waiting(repo: &Path) -> Result<Vec<Waiting>, String> {
    let threads = bottle_engine::lanes::of_other_repos(repo);
    if threads.is_empty() {
        return Ok(Vec::new());
    }
    let known = repos::known();
    let mut all = Vec::new();
    for (key, thread) in threads {
        let place = Place {
            repo: repo.to_path_buf(),
            lane: Lane::of_repos(&key, &thread),
        };
        let pushed = place
            .lane
            .branches(repo, bottle_engine::lanes::OUT, false)?;
        // A few git processes each, so all at once. One that can't be told of is waiting.
        let branches: Vec<String> = std::thread::scope(|scope| {
            let running: Vec<_> = pushed
                .keys()
                .map(|b| scope.spawn(|| !matches!(threads::unmerged(&place, b), Ok(None))))
                .collect();
            pushed
                .keys()
                .zip(running)
                .filter_map(|(b, waiting)| waiting.join().unwrap().then(|| b.clone()))
                .collect()
        });
        if branches.is_empty() {
            continue;
        }
        let from = Theirs {
            label: review::thread_of(place.lane.name()),
            thread: known
                .iter()
                .find(|r| r.key() == key && threads::exists(r, &thread))
                .map(|r| (r.clone(), thread.clone())),
        };
        all.push(Waiting {
            place,
            from,
            branches,
        });
    }
    Ok(all)
}

/// Those, as rows under a heading; nothing if there are none.
fn others_items(repo: &Path) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    for waiting in others_waiting(repo)? {
        for item in lane_items(&waiting.place, None)? {
            if let Item::Branch(b) = item
                && waiting.branches.contains(&b.name)
            {
                items.push(Item::Branch(Branch {
                    from: Some(waiting.from.clone()),
                    ..b
                }));
            }
        }
    }
    if !items.is_empty() {
        items.insert(0, Item::Part("From other repos' threads".into()));
    }
    Ok(items)
}

/// A thread's view: up to its repo, then the branches in its lanes, the agent's and yours, and
/// those the agent deleted that it kept versions of, newest first, each with its versions to
/// unfold. If it works in other repos too, each repo's are under its name, its own first.
fn thread_items(repo: &Repo, thread: &str) -> Result<Vec<Item>, String> {
    let view = View::Thread(repo.clone(), thread.to_string());
    let mut items = vec![way_up(&view, repo.name.clone(), String::new())];
    // One whose record can't be read still has its lane.
    let working = threads::load_any(repo, thread).map(|t| threads::working(repo, &t));
    let working = working.unwrap_or_default();
    if working.len() < 2 {
        items.extend(lane_items(
            &Place {
                repo: repo.path.clone(),
                lane: Lane::of(thread),
            },
            None,
        )?);
        return Ok(items);
    }
    // Each repo's, all at once.
    let found: Vec<_> = std::thread::scope(|scope| {
        let running: Vec<_> = working
            .iter()
            .map(|one| {
                scope.spawn(|| {
                    if !one.is_there() {
                        return Err(format!("It isn't at {} any more.", one.repo.display()));
                    }
                    let place = Place {
                        repo: one.repo.clone(),
                        lane: one.lane.clone(),
                    };
                    lane_items(&place, Some(&one.title(repo)))
                })
            })
            .collect();
        running.into_iter().map(|r| r.join().unwrap()).collect()
    });
    for (one, found) in working.iter().zip(found) {
        items.push(Item::Part(one.title(repo)));
        // What's wrong with one doesn't keep you from the rest.
        items.extend(found.unwrap_or_else(|e| vec![Item::Note(e)]));
    }
    Ok(items)
}

/// What a thread's view has of its lane at `place`: its branches, and what's its beside them. `name`
/// is the repo's, if the view has other repos to tell it from.
fn lane_items(place: &Place, name: Option<&str>) -> Result<Vec<Item>, String> {
    use bottle_engine::lanes::{IN, OUT};
    let (repo, lane) = (place.repo.as_path(), &place.lane);
    let mut items = Vec::new();
    let out = lane.branches(repo, OUT, false)?;
    let in_ = lane.branches(repo, IN, false)?;
    let versions = lane.versions(repo)?;
    let names: std::collections::BTreeSet<&String> = out
        .keys()
        .chain(in_.keys())
        .chain(versions.keys())
        .collect();
    // When each version was made, and what it says, read at once.
    let commits: std::collections::BTreeSet<&String> =
        versions.values().flatten().map(|(_, c)| c).collect();
    let mut said: std::collections::BTreeMap<String, (Option<f64>, String)> = Default::default();
    if !commits.is_empty() {
        let mut args = vec!["show", "-s", "--format=%H %ct %s"];
        args.extend(commits.iter().map(|c| c.as_str()));
        for line in git::git(&args, Some(repo))?.lines() {
            let mut words = line.splitn(3, ' ');
            if let (Some(commit), Some(when)) = (words.next(), words.next()) {
                let subject = words.next().unwrap_or_default().to_string();
                said.insert(commit.into(), (when.parse().ok(), subject));
            }
        }
    }
    // Yours of its branches, and curate's reviews of them, its own whichever lane has them.
    let listed: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let of = bottle_engine::remnants::Remnants::read(repo)?.of_thread(lane.name(), &listed);
    if names.is_empty() {
        items.push(Item::Note("No branches in its lanes yet.".into()));
    }
    // Your own branches, by the commit they're at, with what they track.
    let mut local: std::collections::BTreeMap<String, Vec<(String, String)>> = Default::default();
    let heads = git::git(
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname:lstrip=2) %(upstream)",
            "refs/heads",
        ],
        Some(repo),
    )?;
    for line in heads.lines() {
        let mut words = line.splitn(3, ' ');
        let (Some(commit), Some(name)) = (words.next(), words.next()) else {
            continue;
        };
        let upstream = words.next().unwrap_or_default();
        local
            .entry(commit.into())
            .or_default()
            .push((name.into(), upstream.into()));
    }
    // Each takes a git process or a few, the size a walk of what only it has: all at once.
    let found: std::collections::BTreeMap<String, Branch> = std::thread::scope(|scope| {
        let running: Vec<_> = names
            .iter()
            .map(|name| {
                let (out, in_, local, of) = (out.get(*name), in_.get(*name), &local, &of);
                let versions: Vec<Version> = versions
                    .get(*name)
                    .into_iter()
                    .flatten()
                    .map(|(n, commit)| {
                        let (when, subject) = said.get(commit).cloned().unwrap_or_default();
                        Version {
                            branch: name.to_string(),
                            n: *n,
                            commit: commit.clone(),
                            when,
                            subject,
                        }
                    })
                    .collect();
                scope.spawn(move || lane_branch(place, name, (out, in_), versions, local, of))
            })
            .collect();
        running
            .into_iter()
            .map(|r| r.join().unwrap())
            .map(|b| (b.name.clone(), b))
            .collect()
    });
    // Newest first, by its last commit.
    let mut branches: Vec<Branch> = found.into_values().collect();
    // At one moment, the later name first: genie/x-2 before genie/x-1.
    branches.sort_by(|a, b| {
        b.when
            .unwrap_or_default()
            .total_cmp(&a.when.unwrap_or_default())
            .then_with(|| b.name.cmp(&a.name))
    });
    items.extend(branches.into_iter().map(Item::Branch));
    // What's its beside them: yours of branches gone from its lanes, reviews of them, and what
    // dropped reviews of its branches left.
    let gone = bottle_engine::remnants::Remnants {
        locals: of
            .locals
            .iter()
            .filter(|l| l.of.as_ref().is_some_and(|o| !listed.contains(&o.branch)))
            .cloned()
            .collect(),
        reviews: of
            .reviews
            .iter()
            .filter(|r| r.of.as_ref().is_some_and(|o| !listed.contains(&o.branch)))
            .cloned()
            .collect(),
        dropped: of.dropped.clone(),
    };
    if !gone.is_empty() {
        items.push(Item::Part(match name {
            Some(name) => format!("Beside its lanes in {name}"),
            None => "Beside its lanes".into(),
        }));
        items.extend(remnant_items(repo, &gone, false));
    }
    Ok(items)
}

/// A row each for `remnants`, with what it is and its size to come: in a thread's view, or the
/// repo's (`left`, of threads that aren't).
fn remnant_items(
    repo: &Path,
    remnants: &bottle_engine::remnants::Remnants,
    left: bool,
) -> Vec<Item> {
    let walk = |refs: Vec<String>| {
        Size::Pending(Walk::Git {
            repo: repo.to_path_buf(),
            revs: refs.clone(),
            excluded: refs,
        })
    };
    let mut items = Vec::new();
    for local in &remnants.locals {
        let of = local.of.as_ref();
        let note = match (left, of) {
            (true, Some(of)) => format!(
                "your branch of {}'s {}, a thread no more",
                review::thread_of(&of.thread),
                of.branch
            ),
            (_, Some(of)) if of.branch != local.name => {
                format!("your branch of {}, gone", of.branch)
            }
            _ => "your branch of it, gone from its lanes".into(),
        };
        items.push(Item::Remnant(Remnant {
            repo: repo.to_path_buf(),
            label: local.name.clone(),
            note,
            size: walk(vec![format!("refs/heads/{}", local.name)]),
            what: Leftover::Branch(local.clone()),
        }));
    }
    for review in &remnants.reviews {
        let mut note = "curate's review".to_string();
        if !review.working_there {
            note += ", its branch gone";
        }
        if let (true, Some(of)) = (left, &review.of) {
            note += &format!(", of {}'s, a thread no more", review::thread_of(&of.thread));
        }
        items.push(Item::Remnant(Remnant {
            repo: repo.to_path_buf(),
            label: review.working.clone(),
            note,
            size: walk(vec![review.clean.clone(), review.approvals.clone()]),
            what: Leftover::Review(review.clone()),
        }));
    }
    for dropped in &remnants.dropped {
        items.push(Item::Remnant(Remnant {
            repo: repo.to_path_buf(),
            label: dropped.name.clone(),
            note: "the clean line of a review dropped, kept for its commits".into(),
            size: walk(vec![format!("refs/heads/{}", dropped.name)]),
            what: Leftover::Dropped(dropped.clone()),
        }));
    }
    items
}

/// The TUI as text for a program to read, for when there's no terminal to show it on: a line
/// per item, its fields split by tabs, and each table's header line before its rows, with a PATH
/// column at the end.
pub fn listing(items: &[Item]) -> String {
    let path = |p: &Path| p.display().to_string();
    let lines = items.iter().map(|item| -> Vec<String> {
        match item {
            Item::Heading(title) | Item::Part(title) | Item::Note(title) => vec![title.clone()],
            Item::Proposal(p) => vec![
                p.store.label.clone(),
                p.thread.clone(),
                p.branch.clone(),
                changes(p),
            ],
            Item::Left(left) => vec![
                left.repo.name.clone(),
                left.thread.clone(),
                left.summary(),
                path(&left.path),
            ],
            Item::Open {
                label,
                path: at,
                columns,
                note,
            } => {
                let mut row = vec![label.clone()];
                row.extend(columns.iter().map(Cell::shown));
                row.push(path(at));
                if !note.is_empty() {
                    row.push(note.clone());
                }
                row
            }
            Item::Thread {
                name,
                path: at,
                columns,
                ..
            } => {
                let mut row = vec![name.clone()];
                row.extend(columns.iter().map(Cell::shown));
                row.push(at.as_deref().map(path).unwrap_or_default());
                row
            }
            Item::Go { label, note, .. } => {
                let mut row = vec![label.clone()];
                if !note.is_empty() {
                    row.push(note.clone());
                }
                row
            }
            Item::Branch(b) => {
                let mut row: Vec<String> = b.from.iter().map(|f| f.label.clone()).collect();
                row.extend([
                    b.name.clone(),
                    b.lanes.clone(),
                    b.size.shown(),
                    b.local.join(","),
                    if b.review { "review" } else { "" }.into(),
                    versions(b.versions.len()),
                    b.subject.clone(),
                ]);
                row
            }
            Item::Version(v) => vec![
                v.branch.clone(),
                format!("version {}", v.n),
                v.commit.clone(),
                v.subject.clone(),
            ],
            Item::Remnant(r) => vec![r.label.clone(), r.size.shown(), r.note.clone()],
            Item::Table { header, .. } => [header.clone(), vec!["PATH".into()]].concat(),
        }
    });
    lines.map(|fields| fields.join("\t") + "\n").collect()
}

/// How many versions: "1 version", "3 versions".
fn versions(n: usize) -> String {
    count(n, "version")
}

/// What a proposal changes, in a few words: how many files, and whether rules/ is among them.
fn changes(p: &Proposal) -> String {
    let n = p.files.len();
    let files = format!("{n} file{}", if n == 1 { "" } else { "s" });
    if p.rules() {
        format!("{files}, rules/")
    } else {
        files
    }
}

pub struct Tui {
    /// What the title says it shows; nothing for just "Notes".
    pub title: String,
    /// The view above this one, which `-` goes to.
    pub up: Option<View>,
    items: Vec<Item>,
    /// A `g` typed, waiting for the second of `gg`.
    g: bool,
    /// A `z` typed, waiting for the second of vim's fold commands.
    z: bool,
    /// The branches whose versions are shown, as vim's open folds.
    unfolded: std::collections::BTreeSet<BranchKey>,
    /// A search being typed, after `/`.
    typing: Option<String>,
    /// The last search, which `n` and `N` look for again.
    searched: String,
    /// How many rows the list showed last, for a page's scroll.
    page: usize,
    state: ListState,
    /// What the last action came to.
    pub status: String,
    /// Whether leaving can move your shell to a directory, shell.sh's function being there to:
    /// `!` is offered only then.
    pub moves: bool,
    /// Whether there's a curate, which `c` reviews with: without, it checks out.
    pub curate: bool,
    /// The thread whose view this is, if it's one's: `a` attaches to it from any row. None in an
    /// archived one's.
    pub thread: Option<(Repo, String)>,
    /// Whether it's the view of an archived thread, whose branches are looked at and deleted, not
    /// reviewed.
    pub archived: bool,
}

impl Tui {
    pub fn new(items: Vec<Item>) -> Tui {
        let mut tui = Tui {
            title: String::new(),
            up: None,
            items,
            g: false,
            z: false,
            unfolded: Default::default(),
            typing: None,
            searched: String::new(),
            page: 20,
            state: ListState::default(),
            status: String::new(),
            moves: false,
            curate: true,
            thread: None,
            archived: false,
        };
        // A repo's first thread, the most recently active, since that's where you're usually
        // going. Otherwise the first row that isn't to another view: what's here comes first.
        let first = tui
            .choosable()
            .find(|i| {
                matches!(
                    tui.items[*i],
                    Item::Thread {
                        state: ThreadIs::Running | ThreadIs::Down,
                        ..
                    }
                )
            })
            .or_else(|| {
                tui.choosable()
                    .find(|i| !matches!(tui.items[*i], Item::Go { .. }))
            })
            .or_else(|| tui.choosable().next());
        tui.state.select(first);
        tui
    }

    /// The TUI's items afresh, the choice kept where it was, as near as there's one.
    pub fn reload(&mut self, items: Vec<Item>) {
        let at = self.state.selected().unwrap_or(0);
        self.items = items;
        // What was unfolded stays so, for what's still there.
        for branch in self.unfolded.clone() {
            self.fold(&branch, false);
        }
        let choosable: Vec<usize> = self.choosable().collect();
        let near = choosable
            .iter()
            .copied()
            .find(|i| *i >= at)
            .or(choosable.last().copied());
        self.state.select(near);
    }

    /// The branches with versions to show.
    fn with_versions(&self) -> Vec<BranchKey> {
        self.items
            .iter()
            .filter_map(|i| match i {
                Item::Branch(b) if !b.versions.is_empty() => Some(b.key()),
                _ => None,
            })
            .collect()
    }

    /// `branch`'s versions shown under it, newest first, or, `close`, not. The row chosen
    /// stays chosen.
    fn fold(&mut self, branch: &BranchKey, close: bool) {
        let Some(at) = self
            .items
            .iter()
            .position(|i| matches!(i, Item::Branch(b) if b.key() == *branch))
        else {
            self.unfolded.remove(branch);
            return;
        };
        let chosen = self.state.selected();
        let shown = self.items[at + 1..]
            .iter()
            .take_while(|i| matches!(i, Item::Version(_)))
            .count();
        self.items.drain(at + 1..at + 1 + shown);
        let mut moved = -(shown as isize);
        if close {
            self.unfolded.remove(branch);
        } else {
            let Item::Branch(b) = &self.items[at] else {
                unreachable!()
            };
            let rows: Vec<Item> = b
                .versions
                .iter()
                .rev()
                .cloned()
                .map(Item::Version)
                .collect();
            moved += rows.len() as isize;
            self.items.splice(at + 1..at + 1, rows);
            self.unfolded.insert(branch.clone());
        }
        if let Some(chosen) = chosen
            && chosen > at
        {
            self.state
                .select(Some((chosen as isize + moved).max(0) as usize));
        }
    }

    fn choosable(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.items.len()).filter(|i| self.items[*i].choosable())
    }

    /// The sections' bounds, as vim's paragraphs: headings are the blank lines between them. Each
    /// section's choosable rows, in order; sections with none left out.
    fn sections(&self) -> Vec<Vec<usize>> {
        let mut sections: Vec<Vec<usize>> = vec![Vec::new()];
        for (i, item) in self.items.iter().enumerate() {
            if matches!(item, Item::Heading(_) | Item::Part(_) | Item::Table { .. }) {
                sections.push(Vec::new());
            } else if item.choosable() {
                sections.last_mut().unwrap().push(i);
            }
        }
        sections.retain(|s| !s.is_empty());
        sections
    }

    /// `}`: to the end of this section, or from its end, the next's; `{`, back: to its start, or
    /// from its start, the previous's. As vim moves by paragraph, staying put at the ends.
    fn section(&mut self, back: bool) {
        let Some(at) = self.state.selected() else {
            return;
        };
        let sections = self.sections();
        let Some(here) = sections.iter().position(|s| s.contains(&at)) else {
            return;
        };
        let to = if back {
            let start = sections[here][0];
            if at > start {
                Some(start)
            } else {
                here.checked_sub(1).map(|p| sections[p][0])
            }
        } else {
            let end = *sections[here].last().unwrap();
            if at < end {
                Some(end)
            } else {
                sections.get(here + 1).map(|n| *n.last().unwrap())
            }
        };
        if let Some(to) = to {
            self.state.select(Some(to));
        }
    }

    /// Move the choice `rows` down (or, `back`, up), to the nearest choosable row there, as vim's
    /// Ctrl-d and Ctrl-f, Ctrl-u and Ctrl-b.
    fn scroll(&mut self, rows: usize, back: bool) {
        let Some(at) = self.state.selected() else {
            return;
        };
        let target = if back {
            at.saturating_sub(rows)
        } else {
            (at + rows).min(self.items.len().saturating_sub(1))
        };
        // The farthest row that far or nearer, moving at least one; past a heading, the next.
        let near = if back {
            self.choosable()
                .find(|i| *i >= target && *i < at)
                .or_else(|| self.choosable().filter(|i| *i < target).last())
        } else {
            self.choosable()
                .filter(|i| *i <= target && *i > at)
                .last()
                .or_else(|| self.choosable().find(|i| *i > target))
        };
        if let Some(near) = near {
            self.state.select(Some(near));
        }
    }

    /// Choose the next row (or, `back`, the one before) whose text has the last search, around
    /// the ends as vim's wrapscan; none found, saying so.
    fn find(&mut self, back: bool) {
        if self.searched.is_empty() {
            return;
        }
        let at = self.state.selected().unwrap_or(0);
        let mut rows: Vec<usize> = self.choosable().collect();
        let split = rows.iter().position(|i| *i > at).unwrap_or(rows.len());
        rows.rotate_left(split);
        if back {
            rows.rotate_right(1);
            rows.reverse();
        }
        match rows
            .into_iter()
            .find(|i| self.items[*i].text().contains(&self.searched))
        {
            Some(found) => self.state.select(Some(found)),
            None => self.status = format!("Pattern not found: {}", self.searched),
        }
    }

    /// Say it's `view`'s, and take the keys of the thread that's of, as it is now.
    fn is_of(&mut self, view: &View) {
        self.title = view.title();
        self.thread = None;
        self.archived = false;
        if let View::Thread(repo, thread) = view {
            self.archived = threads::load_any(repo, thread).is_ok_and(|t| t.archived.is_some());
            if self.archived {
                self.title.push_str(" (archived)");
            } else {
                self.thread = Some((repo.clone(), thread.clone()));
            }
        }
    }

    /// Choose the row that goes to `view`, if there's one: the repo you came up from.
    pub fn select_way_to(&mut self, view: &View) {
        if let Some(at) = self.items.iter().position(|item| match (item, view) {
            (Item::Go { view: to, .. }, _) => to == view,
            (Item::Thread { repo, name, .. }, View::Thread(of, thread)) => {
                (repo, name) == (of, thread)
            }
            _ => false,
        }) {
            self.state.select(Some(at));
        }
    }

    pub fn selected(&self) -> Option<&Item> {
        self.state.selected().map(|i| &self.items[i])
    }

    /// Move the choice to the next choosable row after (or, `back`, before) it, staying put at the
    /// ends.
    fn step(&mut self, back: bool) {
        let Some(at) = self.state.selected() else {
            return;
        };
        let next = if back {
            self.choosable().filter(|i| *i < at).last()
        } else {
            self.choosable().find(|i| *i > at)
        };
        if let Some(next) = next {
            self.state.select(Some(next));
        }
    }

    pub fn press(&mut self, key: KeyEvent) -> Action {
        // Vim's keys for moving; the TUI's own are ones vim doesn't use in a list like this.
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(typed) = &mut self.typing {
            match key.code {
                KeyCode::Enter => {
                    self.searched = self.typing.take().unwrap();
                    self.find(false);
                }
                KeyCode::Esc => self.typing = None,
                KeyCode::Char('c') if control => self.typing = None,
                KeyCode::Backspace => {
                    if typed.pop().is_none() {
                        self.typing = None;
                    }
                }
                KeyCode::Char(c) => typed.push(c),
                _ => {}
            }
            return Action::Nothing;
        }
        let g = std::mem::take(&mut self.g);
        // Vim's folds: za toggles the branch's versions, zo opens and zc closes them, zR opens
        // every branch's and zM closes them all.
        if std::mem::take(&mut self.z) {
            let on = match self.selected() {
                Some(Item::Branch(b)) if !b.versions.is_empty() => Some(b.key()),
                _ => None,
            };
            match (key.code, on) {
                (KeyCode::Char('a'), Some(branch)) => {
                    let open = self.unfolded.contains(&branch);
                    self.fold(&branch, open);
                }
                (KeyCode::Char('o'), Some(branch)) => self.fold(&branch, false),
                (KeyCode::Char('c'), Some(branch)) => self.fold(&branch, true),
                (KeyCode::Char('R'), _) => {
                    for branch in self.with_versions() {
                        self.fold(&branch, false);
                    }
                }
                (KeyCode::Char('M'), _) => {
                    for branch in self.with_versions() {
                        self.fold(&branch, true);
                    }
                }
                _ => {}
            }
            return Action::Nothing;
        }
        match key.code {
            KeyCode::Char('z') => self.z = true,
            // Search, as vim's: / then what to find, n and N for the next and the one before.
            KeyCode::Char('/') => self.typing = Some(String::new()),
            KeyCode::Char('n') => self.find(false),
            KeyCode::Char('N') => self.find(true),
            KeyCode::Char('c') if control => return Action::Leave,
            KeyCode::Char('d') if control => self.scroll(self.page / 2, false),
            KeyCode::Char('u') if control => self.scroll(self.page / 2, true),
            KeyCode::Char('f') if control => self.scroll(self.page, false),
            KeyCode::Char('b') if control => self.scroll(self.page, true),
            KeyCode::Char('q') | KeyCode::Esc => return Action::Leave,
            KeyCode::Char('j') | KeyCode::Down => self.step(false),
            KeyCode::Char('k') | KeyCode::Up => self.step(true),
            KeyCode::Char('g') if !g => self.g = true,
            KeyCode::Char('g') | KeyCode::Home => {
                let first = self.choosable().next();
                self.state.select(first);
            }
            KeyCode::Char('G') | KeyCode::End => {
                let last = self.choosable().last();
                self.state.select(last);
            }
            KeyCode::Char('}') => self.section(false),
            KeyCode::Char('{') => self.section(true),
            // Up a view, as vim-vinegar's - goes up a directory.
            KeyCode::Char('-') => {
                return self.up.clone().map_or(Action::Nothing, Action::Go);
            }
            // The chosen row's own.
            code => {
                let name = match code {
                    KeyCode::Enter => "enter".to_string(),
                    KeyCode::Char(c) if !control => c.to_string(),
                    _ => return Action::Nothing,
                };
                let does = self.row_keys().into_iter().find(|k| k.key == name);
                return does.map_or(Action::Nothing, |k| k.action);
            }
        }
        Action::Nothing
    }

    /// The keys to say under the TUI, and what each does: the chosen row's own, then those of the
    /// ones any row takes that say something here.
    fn keys(&self) -> Vec<(&'static str, &'static str)> {
        let mut keys: Vec<_> = self.row_keys().iter().map(|k| (k.key, k.what)).collect();
        match self.selected() {
            Some(Item::Branch(b)) => {
                if !b.versions.is_empty() {
                    keys.push(("za", "versions"));
                }
                keys.push(("-", "go up"));
            }
            Some(Item::Go { view, .. }) if self.up.as_ref() == Some(view) => {
                keys.push(("-", "go up"));
            }
            _ => {}
        }
        keys.push(("q", "quit"));
        keys
    }

    /// What `c` does: curate's review, if there's a curate.
    fn reviews(&self) -> &'static str {
        match self.curate {
            true => "review in curate",
            false => "check out",
        }
    }

    /// The keys the chosen row takes, each with what to say it does and what it does: the one list
    /// of them, which `press` does and `keys` says, so none is said that does nothing, or does
    /// what's not said.
    fn row_keys(&self) -> Vec<RowKey> {
        let mut keys: Vec<RowKey> = Vec::new();
        let mut add = |key, what, action| keys.push(RowKey { key, what, action });
        let claude =
            |(repo, thread): (&Repo, &String)| Action::Claude(repo.clone(), thread.clone());
        // Claude anywhere in a thread's view, unless the row is of another. Vim's a appends, which
        // a list has no use for.
        let here = self.thread.as_ref().map(|(repo, thread)| (repo, thread));
        let Some(item) = self.selected() else {
            here.into_iter().for_each(|t| add("a", "claude", claude(t)));
            return keys;
        };
        // As netrw: x opens with what the system has for it, D deletes, and R renames.
        let notes = |add: &mut dyn FnMut(&'static str, &'static str, Action), what| {
            if let Some(path) = item.notes() {
                add("x", what, Action::Open(path.to_path_buf()));
                if self.moves {
                    add("!", "cd there", Action::Cd(path.to_path_buf()));
                }
            }
        };
        match item {
            Item::Proposal(p) => {
                add("d", "diff, then accept", Action::Diff(p.clone()));
                add("c", self.reviews(), Action::Review(p.clone()));
                notes(&mut add, "open");
                add("D", "delete", Action::DeleteProposal(p.clone()));
            }
            Item::Remnant(r) => {
                let delete = Action::DeleteRemnant(r.repo.clone(), r.what.clone());
                add("D", "delete", delete);
            }
            Item::Left(left) => {
                notes(&mut add, "open in Obsidian");
                add("D", "delete", Action::Delete(left.clone()));
            }
            Item::Thread {
                repo, name, state, ..
            } => {
                let (repo, name) = (|| repo.clone(), || name.clone());
                let archived = *state == ThreadIs::Archived;
                add("enter", "go in", Action::Go(View::Thread(repo(), name())));
                if !archived {
                    add("a", "claude", Action::Claude(repo(), name()));
                }
                notes(&mut add, "Obsidian");
                if !archived {
                    add("R", "rename", Action::Rename(repo(), name()));
                }
                add("D", "delete", Action::DeleteThread(repo(), name()));
                match state {
                    ThreadIs::Archived => add("A", "unarchive", Action::Unarchive(repo(), name())),
                    _ => add("A", "archive", Action::Archive(repo(), name())),
                }
                match state {
                    ThreadIs::Running => {
                        add("P", "pause", Action::Pause(repo(), name()));
                        add("S", "stop", Action::Stop(repo(), name()));
                    }
                    ThreadIs::Down => add("P", "resume", Action::Pause(repo(), name())),
                    ThreadIs::Archived => {}
                }
            }
            Item::Go { view, .. } => {
                let up = self.up.as_ref() == Some(view);
                let what = if up { "go up" } else { "go in" };
                add("enter", what, Action::Go(view.clone()));
            }
            Item::Branch(b) => {
                // Another repo's thread's says whose it is. No enter: there's nothing in it to go into.
                let theirs = b.from.as_ref().and_then(|f| f.thread.as_ref());
                if let Some(thread) = theirs.map(|(repo, thread)| (repo, thread)).or(here) {
                    add("a", "claude", claude(thread));
                }
                // An archived thread's lane has no remote for curate to have it by.
                if b.out && !self.archived {
                    let review = Action::ReviewBranch(b.place.clone(), b.name.clone());
                    add("c", self.reviews(), review);
                }
                // Only the agent's: yours are yours to review and delete.
                if b.agents() {
                    let delete = Action::DeleteBranch(b.place.clone(), b.name.clone());
                    add("D", "delete", delete);
                }
            }
            Item::Open { .. } => notes(&mut add, "open in Obsidian"),
            // Never chosen.
            Item::Heading(_)
            | Item::Part(_)
            | Item::Note(_)
            | Item::Table { .. }
            | Item::Version(_) => {}
        }
        if let Some(thread) = here
            && !keys.iter().any(|k| k.key == "a")
        {
            let action = claude(thread);
            keys.push(RowKey {
                key: "a",
                what: "claude",
                action,
            });
        }
        keys
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        // The keys on as many lines as they take, up to two: a row's that won't fit on one
        // wrapped, and on a terminal too narrow for two, the rest cut off.
        let help_height = match &self.typing {
            Some(_) => 1,
            None => {
                let keys = self.keys();
                let widths: Vec<usize> = keys
                    .iter()
                    .map(|(key, what)| key.chars().count() + 1 + what.chars().count())
                    .collect();
                key_rows(&widths, frame.area().width as usize).len().min(2) as u16
            }
        };
        let [list, help, status] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(help_height.clamp(1, 2)),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        self.page = (list.height as usize).saturating_sub(2).max(1);
        // The proposals' columns, each as wide as its widest.
        let width = |f: fn(&Proposal) -> usize| {
            self.items
                .iter()
                .filter_map(|i| match i {
                    Item::Proposal(p) => Some(f(p)),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };
        let (store_w, thread_w, branch_w) = (
            width(|p| p.store.label.chars().count()),
            width(|p| p.thread.chars().count()),
            width(|p| p.branch.chars().count()),
        );
        let left_width = |f: fn(&Left) -> usize| {
            self.items
                .iter()
                .filter_map(|i| match i {
                    Item::Left(l) => Some(f(l)),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };
        // Its tables, the threads' and the archived threads', each starting at its header: each
        // column as wide as its widest, its header's included. Each row's table, by its index.
        let mut tables: Vec<Vec<usize>> = Vec::new();
        let mut table_of: Vec<usize> = Vec::new();
        for item in &self.items {
            let cells = match item {
                Item::Table { header, .. } => {
                    tables.push(Vec::new());
                    Some(header.clone())
                }
                Item::Open { label, columns, .. }
                | Item::Thread {
                    name: label,
                    columns,
                    ..
                } if !columns.is_empty() => {
                    let cells = columns.iter().map(Cell::shown);
                    Some(std::iter::once(label.clone()).chain(cells).collect())
                }
                _ => None,
            };
            table_of.push(tables.len().saturating_sub(1));
            let (Some(cells), Some(table_w)) = (cells, tables.last_mut()) else {
                continue;
            };
            for (n, cell) in cells.iter().enumerate() {
                let w = cell.chars().count();
                match table_w.get_mut(n) {
                    Some(width) => *width = (*width).max(w),
                    None => table_w.push(w),
                }
            }
        }
        let no_table = Vec::new();
        let cells = |i: usize, cells: &[String]| -> String {
            let table_w = tables.get(table_of[i]).unwrap_or(&no_table);
            cells
                .iter()
                .zip(table_w)
                .map(|(cell, w)| format!("{cell:w$}"))
                .collect::<Vec<_>>()
                .join("  ")
                .trim_end()
                .to_string()
        };
        let branch_width = |f: fn(&Branch) -> usize| {
            self.items
                .iter()
                .filter_map(|i| match i {
                    Item::Branch(b) => Some(f(b)),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };
        let from_w = branch_width(|b| b.from.as_ref().map_or(0, |f| f.label.chars().count()));
        let pushed_w = branch_width(|b| b.name.chars().count());
        let remnant_width = |f: fn(&Remnant) -> usize| {
            self.items
                .iter()
                .filter_map(|i| match i {
                    Item::Remnant(r) => Some(f(r)),
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };
        let remnant_w = remnant_width(|r| r.label.chars().count());
        let remnant_size_w = remnant_width(|r| r.size.shown().chars().count());
        let lanes_w = branch_width(|b| b.lanes.chars().count());
        let size_w = branch_width(|b| b.size.shown().chars().count());
        let (repo_w, left_w) = (
            left_width(|l| l.repo.name.chars().count()),
            left_width(|l| l.thread.chars().count()),
        );
        let rows: Vec<ListItem> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let line = match item {
                    Item::Heading(title) => Line::from(title.clone().bold()),
                    Item::Part(title) => {
                        let title = Line::from(title.clone().bold());
                        return if i == 0 {
                            ListItem::new(title)
                        } else {
                            ListItem::new(vec![Line::default(), title])
                        };
                    }
                    // A blank line before a table: the threads', the archived threads'.
                    Item::Table { header, .. } => {
                        let header = Line::from(cells(i, header)).dim();
                        return if i == 0 {
                            ListItem::new(header)
                        } else {
                            ListItem::new(vec![Line::default(), header])
                        };
                    }
                    Item::Note(note) => Line::from(note.clone().dim().italic()),
                    Item::Proposal(p) => {
                        let mut spans = vec![
                            Span::from(format!("{:store_w$}  ", p.store.label)).dim(),
                            Span::from(format!("{:thread_w$}  ", p.thread)).cyan(),
                            Span::from(format!("{:branch_w$}  ", p.branch)),
                            Span::from(format!(
                                "{} file{}",
                                p.files.len(),
                                if p.files.len() == 1 { "" } else { "s" }
                            ))
                            .dim(),
                        ];
                        if p.rules() {
                            // A change to what every agent is given without asking.
                            spans.push(Span::from("  rules/").yellow().bold());
                        }
                        Line::from(spans)
                    }
                    Item::Left(l) => Line::from(vec![
                        Span::from(format!("{:repo_w$}  ", l.repo.name)).dim(),
                        Span::from(format!("{:left_w$}  ", l.thread)).cyan(),
                        Span::from(l.summary()).dim(),
                    ]),

                    Item::Open { label, columns, .. }
                    | Item::Thread {
                        name: label,
                        columns,
                        ..
                    } if !columns.is_empty() => {
                        let shown = columns.iter().map(Cell::shown);
                        let row: Vec<String> =
                            std::iter::once(label.clone()).chain(shown).collect();
                        let row = cells(i, &row);
                        let first = tables.get(table_of[i]).map_or(0, |t| t[0]);
                        let (name, rest) = row.split_at(first.min(row.len()));
                        Line::from(vec![
                            Span::from(name.to_string()).bold(),
                            Span::from(rest.to_string()),
                        ])
                    }
                    Item::Open { label, note, .. } if !note.is_empty() => Line::from(vec![
                        Span::from(label.clone()),
                        Span::from(format!("  {note}")).dim(),
                    ]),
                    Item::Open { label, .. } => Line::from(label.clone()),
                    Item::Thread { name, .. } => Line::from(name.clone()),
                    Item::Go {
                        view, label, note, ..
                    } => {
                        let mut spans = vec![Span::from(label.clone()).bold()];
                        if self.up.as_ref() == Some(view) {
                            spans.insert(0, Span::from("↑ ").dim());
                        }
                        if !note.is_empty() {
                            spans.push(Span::from(format!("  {note}")).yellow());
                        }
                        Line::from(spans)
                    }
                    Item::Branch(b) => {
                        let lanes = Span::from(format!("{:lanes_w$}  ", b.lanes));
                        let lanes = match b.lanes.split(' ').next() {
                            Some("diverged" | "unrelated") => lanes.red(),
                            Some("agent" | "user") if b.lanes.contains(' ') => lanes.yellow(),
                            _ => lanes.dim(),
                        };
                        let size = b.size.shown();
                        let name = Span::from(format!("{:pushed_w$}  ", b.name));
                        // Whose it is stands out where that's said, as a proposal's does.
                        let mut spans = match &b.from {
                            Some(from) => {
                                vec![Span::from(format!("{:from_w$}  ", from.label)).cyan(), name]
                            }
                            None => vec![name.cyan()],
                        };
                        spans.extend([
                            lanes,
                            Span::from(format!("{size:>size_w$}  ")),
                            Span::from(b.when.map(ago).unwrap_or_default()).dim(),
                        ]);
                        if !b.local.is_empty() {
                            spans.push(Span::from(format!("  [{}]", b.local.join(", "))).green());
                        }
                        if b.review {
                            spans.push(Span::from("  review").yellow());
                        }
                        if !b.versions.is_empty() {
                            let open = self.unfolded.contains(&b.key());
                            let mark = if open { "▾" } else { "▸" };
                            spans.push(
                                Span::from(format!("  {mark} {}", versions(b.versions.len())))
                                    .dim(),
                            );
                        }
                        spans.push(Span::from(format!("  {}", b.subject)));
                        Line::from(spans)
                    }
                    // Under its branch, newest first, as git's reflog lists them.
                    Item::Version(v) => Line::from(vec![
                        Span::from(format!("  version {:<3} ", v.n)).dim(),
                        Span::from(format!("{}  ", &v.commit[..12.min(v.commit.len())])).dim(),
                        Span::from(format!("{}  ", v.when.map(ago).unwrap_or_default())).dim(),
                        Span::from(v.subject.clone()).dim(),
                    ]),
                    Item::Remnant(r) => Line::from(vec![
                        Span::from(format!("{:remnant_w$}  ", r.label)).cyan(),
                        Span::from(format!("{:>remnant_size_w$}  ", r.size.shown())),
                        Span::from(r.note.clone()).dim(),
                    ]),
                };
                ListItem::new(line)
            })
            .collect();
        let block = Block::bordered()
            .title(
                Line::from(if self.title.is_empty() {
                    " Notes ".to_string()
                } else {
                    format!(" Notes · {} ", self.title)
                })
                .bold(),
            )
            .border_style(Style::new().dark_gray());
        let tui = List::new(rows)
            .block(block)
            .highlight_symbol("▸ ")
            .highlight_spacing(ratatui::widgets::HighlightSpacing::Always)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(tui, list, &mut self.state);
        let mut spans: Vec<Vec<Span>> = Vec::new();
        let keys = self.keys();
        for (key, what) in keys {
            spans.push(vec![
                Span::from(key).bold().fg(Color::Cyan),
                Span::from(format!(" {what}")).dim(),
            ]);
        }
        let help_lines = match &self.typing {
            Some(typed) => vec![Line::from(format!("/{typed}"))],
            None => key_lines(spans, frame.area().width as usize),
        };
        frame.render_widget(Paragraph::new(help_lines), help);
        frame.render_widget(
            Paragraph::new(Line::from(format!(" {}", self.status))),
            status,
        );
    }
}

/// A key the chosen row takes: its name, what to say it does, and what it does.
struct RowKey {
    key: &'static str,
    what: &'static str,
    action: Action,
}

type Screen = Terminal<CrosstermBackend<Stdout>>;

/// The TUI's screen, cleared: a new Terminal, which draws all of it, as nothing's there. Not
/// ratatui's clear, which asks the terminal where its cursor is, and waits on one that won't say.
fn enter() -> io::Result<Screen> {
    terminal::enable_raw_mode()?;
    execute!(
        io::stdout(),
        terminal::EnterAlternateScreen,
        terminal::Clear(terminal::ClearType::All),
        cursor::Hide
    )?;
    Terminal::new(CrosstermBackend::new(io::stdout()))
}

fn leave() {
    let _ = execute!(io::stdout(), cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}

/// Between the keys under the TUI.
const KEY_GAP: &str = "  ·  ";

/// The keys, each `widths` wide, split into rows that fit `width` after the leading space: the
/// indices of each row's. One that fits on no row still gets one of its own.
fn key_rows(widths: &[usize], width: usize) -> Vec<Vec<usize>> {
    let gap = KEY_GAP.chars().count();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut used = 0;
    for (n, w) in widths.iter().enumerate() {
        match rows.last_mut() {
            Some(row) if used + gap + w <= width => {
                row.push(n);
                used += gap + w;
            }
            _ => {
                rows.push(vec![n]);
                used = 1 + w;
            }
        }
    }
    rows
}

/// The keys' spans, one group a key, as the lines under the TUI: as many as they take.
fn key_lines(keys: Vec<Vec<Span<'static>>>, width: usize) -> Vec<Line<'static>> {
    let widths: Vec<usize> = keys
        .iter()
        .map(|k| k.iter().map(|s| s.content.chars().count()).sum())
        .collect();
    let mut keys: Vec<Option<Vec<Span>>> = keys.into_iter().map(Some).collect();
    key_rows(&widths, width)
        .into_iter()
        .map(|row| {
            let mut spans = vec![Span::from(" ")];
            for (i, n) in row.into_iter().enumerate() {
                if i > 0 {
                    spans.push(Span::from(KEY_GAP).dark_gray());
                }
                spans.extend(keys[n].take().unwrap_or_default());
            }
            Line::from(spans)
        })
        .collect()
}

/// Run `f` on the terminal as it is outside the TUI, then back to the TUI.
fn outside<T>(screen: &mut Screen, f: impl FnOnce() -> T) -> io::Result<T> {
    leave();
    let done = f();
    *screen = enter()?;
    Ok(done)
}

/// `command` run on the terminal, outside the TUI: what the engine has asked there (review.rs).
fn on_terminal(command: &mut Command) -> io::Result<ExitStatus> {
    command.status()
}

/// Asked on the terminal, a line answered: yes or not.
fn yes(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    let _ = bottle_engine::timing::waiting(|| io::stdin().lock().read_line(&mut answer));
    matches!(answer.trim(), "y" | "Y" | "yes")
}

/// What failed, kept on the terminal until it's read.
fn shown(e: String) -> String {
    eprintln!("\nbottle: {e}");
    print!("Press Enter to go back to the TUI. ");
    let _ = io::stdout().flush();
    let _ = io::stdin().lock().read_line(&mut String::new());
    e
}

fn diff_then_accept(p: &Proposal) -> String {
    let read = match review::diff(&on_terminal, p) {
        Ok(read) => read,
        Err(e) => return shown(e),
    };
    let asked = format!(
        "\nAccept {} from {} into {}?",
        p.branch, p.thread, p.store.title
    );
    if !yes(&asked) {
        return format!("Left {} from {} as it is", p.branch, p.thread);
    }
    review::accept(&on_terminal, p, &read).unwrap_or_else(shown)
}

/// Delete a proposal from its thread's lane, once you've typed its branch's name, as for any
/// branch with what main hasn't. What's deleted is the commit you were asked about.
fn delete_proposal(p: &Proposal) -> String {
    let asked = match review::tip(p) {
        Ok(asked) => asked,
        Err(e) => return shown(e),
    };
    println!(
        "\n{} from {} changes {}. Deleting it from {}'s lane can't be undone, and nothing of it reaches {}.",
        p.branch,
        p.thread,
        p.files.join(", "),
        p.thread,
        p.store.title
    );
    let typed = prompt::input(&format!("Type {} to delete it: ", p.branch));
    if typed.map(|t| t.trim().to_string()) != Some(p.branch.clone()) {
        return format!("Kept {} from {}", p.branch, p.thread);
    }
    review::delete(p, &asked).unwrap_or_else(shown)
}

/// Begin (or go back to) curate's review of a proposal, in its store, for you to carry on with
/// once bottle's gone: where.
fn review_proposal(p: &Proposal) -> Result<(String, PathBuf), String> {
    review::begin_review(&on_terminal, p)?;
    Ok((
        format!("{} from {}", p.branch, p.thread),
        p.store.path.clone(),
    ))
}

/// Begin (or go back to) curate's review of a thread's branch, at `place`, in the repo it's in, for
/// you to carry on with once bottle's gone: where.
fn review_branch(place: &Place, branch: &str) -> Result<(String, PathBuf), String> {
    review::begin_branch_review(&on_terminal, place, branch)?;
    let thread = review::thread_of(place.lane.name());
    Ok((format!("{branch} from {thread}"), place.repo.clone()))
}

/// The notes at `path` made, if they're a shared store no thread has made yet. Any other notes
/// listed are there already.
fn made(path: &Path) -> Result<(), String> {
    if path.join(".git").exists() {
        return Ok(());
    }
    bottle_engine::notes::ensure_store(path)
}

/// Delete a thread's branch, at `place`, once you've said so: y if all of it is in main already, or
/// the agent has deleted it, which was done with it; its name typed if not.
fn delete_branch(place: &Place, branch: &str) -> String {
    let thread = review::thread_of(place.lane.name());
    let unmerged = match threads::unmerged(place, branch) {
        Ok(unmerged) => unmerged,
        Err(e) => return shown(e),
    };
    let plan = match threads::Plan::read(place, branch) {
        Ok(plan) => plan,
        Err(e) => return shown(e),
    };
    // Its review's clean line, if it has commits nothing else does: lost with it.
    let review_loses = match &plan.review {
        Some(r) => r.loses(&place.repo).unwrap_or(0),
        None => 0,
    };
    let mut with = Vec::new();
    if plan.your_lane == threads::YourLane::Goes {
        with.push("your lane's".to_string());
    }
    if !plan.locals.is_empty() {
        with.push(format!("your {}", plan.locals.join(", ")));
    }
    if plan.review.is_some() {
        with.push("its review in curate".to_string());
    }
    let with = match with.len() {
        0 => String::new(),
        1 => format!(", and with it {}", with[0]),
        n => format!(
            ", and with it {}, and {}",
            with[..n - 1].join(", "),
            with[n - 1]
        ),
    };
    if review_loses > 0 {
        println!(
            "\nIts review has {} approved that nothing else has, which goes with it.",
            count(review_loses, "commit")
        );
    }
    let sure = match (&unmerged, review_loses) {
        (None, 0) => yes(&format!(
            "\n{branch}: everything in it is in main already. Delete it from {thread}'s lane{with}?"
        )),
        (what, _) => {
            if let Some(what) = what {
                println!("\n{branch} has what main hasn't: {what}. Deleting it can't be undone.");
            }
            if !with.is_empty() {
                println!("It goes{with}.");
            }
            if plan.agent_deleted(place) {
                yes(&format!("The agent deleted {branch}. Delete it for good?"))
            } else {
                prompt::input(&format!("Type {branch} to delete it: "))
                    .map(|t| t.trim().to_string())
                    == Some(branch.to_string())
            }
        }
    };
    if !sure {
        return format!("Kept {branch}");
    }
    // Yours with commits nowhere else stays, unless you say.
    let your_lane = match plan.your_lane {
        threads::YourLane::Only(n) => yes(&format!(
            "Your lane's {branch} has {} nowhere else. Delete it too?",
            count(n, "commit")
        )),
        _ => false,
    };
    match threads::delete_branch(place, &plan, your_lane) {
        Ok(deleted) => {
            let mut also = Vec::new();
            if deleted.your_lane {
                also.push("from your lane too".to_string());
            }
            if !deleted.yours.is_empty() {
                also.push(format!("your {}", deleted.yours.join(", ")));
            }
            if deleted.review {
                also.push("its review".to_string());
            }
            match also.is_empty() {
                true => format!("Deleted {branch}"),
                false => format!("Deleted {branch}, {}", also.join(", and ")),
            }
        }
        Err(e) => shown(e),
    }
}

/// Delete a thread's remnant, asked first, its name typed if it has commits nothing else does.
fn delete_remnant(repo: &Path, what: &Leftover) -> String {
    let (name, lost) = match what {
        Leftover::Branch(l) | Leftover::Dropped(l) => (l.name.clone(), l.loses(repo)),
        Leftover::Review(r) => (format!("the review of {}", r.working), r.loses(repo)),
    };
    let lost = match lost {
        Ok(n) => n,
        Err(e) => return shown(e),
    };
    let sure = match lost {
        0 => yes(&format!(
            "\nDelete {name}? Nothing's lost that another branch hasn't."
        )),
        n => {
            println!(
                "\n{name} has {} nothing else has. Deleting it can't be undone.",
                count(n, "commit")
            );
            let typed = match what {
                Leftover::Review(r) => r.working.clone(),
                _ => name.clone(),
            };
            prompt::input(&format!("Type {typed} to delete it: ")).map(|t| t.trim().to_string())
                == Some(typed)
        }
    };
    if !sure {
        return format!("Kept {name}");
    }
    let done = match what {
        Leftover::Review(r) => threads::drop_review(repo, r),
        Leftover::Branch(l) | Leftover::Dropped(l) => l.delete(repo),
    };
    match done {
        Ok(()) => format!("Deleted {name}"),
        Err(e) => shown(e),
    }
}

/// Rename the thread, to a name typed, as `bottle rename` would: a paused one only.
fn rename(engine: &Engine, repo: &Repo, thread: &str) -> String {
    let typed = prompt::input(&format!("\nRename {thread} to (nothing to keep it): "))
        .map(|t| t.trim().to_string())
        .unwrap_or_default();
    if typed.is_empty() || typed == thread {
        return format!("Kept {thread}'s name");
    }
    let renamed =
        threads::load(repo, thread).and_then(|t| threads::rename(engine, repo, &t, &typed));
    match renamed {
        Ok(t) => format!(
            "Renamed {thread} to {typed}{}",
            threads::unchanged(repo, &t)
        ),
        Err(e) => shown(e),
    }
}

/// Delete the thread, archived or not, once you, told what that loses, type its name.
fn delete_thread(engine: &Engine, repo: &Repo, thread: &str) -> String {
    println!();
    let deleted = threads::load_any(repo, thread).and_then(|t| delete_asking(engine, repo, &t));
    match deleted {
        Ok(true) => format!("Deleted {thread}"),
        Ok(false) => format!("Kept {thread}"),
        Err(e) => shown(e),
    }
}

/// Archive the thread, pausing it first if it has a bottle and you agree.
fn archive_thread(engine: &Engine, repo: &Repo, thread: &str) -> String {
    println!();
    let archived = threads::load(repo, thread).and_then(|t| archive_asking(engine, repo, &t));
    match archived {
        Ok(true) => format!("Archived {thread}"),
        Ok(false) => format!("Kept {thread} as it was"),
        Err(e) => shown(e),
    }
}

/// Archive the thread if it's paused, as there's nothing to ask then: false if there is. The TUI
/// stays up meanwhile, or what the terminal had before it would flash by. False too if something else
/// is being done to it, as waiting for that is said.
fn archive_paused(engine: &Engine, repo: &Repo, thread: &str) -> Result<bool, String> {
    let thread = threads::load(repo, thread)?;
    if threads::state_of(engine, repo, &thread)? != bottle_engine::bottles::State::Paused {
        return Ok(false);
    }
    Ok(threads::archive_now(engine, repo, &thread)?.is_some())
}

/// Pause the thread, asking its agent to get ready, as `bottle pause` does; resume one that's
/// paused or stopped, as `bottle start` does: Claude starts once it's attached to (`a`).
fn pause_or_resume(engine: &Engine, repo: &Repo, thread: &str) -> String {
    println!();
    let done = threads::load(repo, thread).and_then(|t| {
        let state = threads::state_of(engine, repo, &t)?;
        if state == bottle_engine::bottles::State::Running {
            bottle_engine::task::say!(engine.task(), "threads", "Pausing thread {thread}...");
            threads::pause(engine, repo, &t, true).map(|()| format!("Paused {thread}"))
        } else {
            bottle_engine::task::say!(engine.task(), "threads", "Resuming thread {thread}...");
            threads::start(engine, repo, &t, false).map(|_| format!("Resumed {thread}"))
        }
    });
    done.unwrap_or_else(shown)
}

/// Stop the thread, its disk kept, as `bottle stop` does: `P` resumes it.
fn stop_thread(engine: &Engine, repo: &Repo, thread: &str) -> String {
    println!();
    bottle_engine::task::say!(engine.task(), "threads", "Stopping thread {thread}...");
    threads::load(repo, thread)
        .and_then(|t| threads::stop(engine, repo, &t))
        .map_or_else(shown, |_| format!("Stopped {thread}"))
}

/// The file shell.sh's function reads, once bottle's gone, for where to move your shell to.
const CD_FILE: &str = "BOTTLE_CD_FILE";

/// Have your shell moved to `path` once bottle's gone, by shell.sh's function.
fn cd_to(path: &Path) -> Result<(), String> {
    let file =
        std::env::var_os(CD_FILE).ok_or("shell.sh's function isn't there to move your shell")?;
    std::fs::write(&file, path.as_os_str().as_encoded_bytes())
        .map_err(|e| format!("{}: {e}", Path::new(&file).display()))
}

/// Delete what a deleted thread left, once its name's typed.
fn delete_left(left: &Left) -> String {
    println!(
        "\n{}'s notes, in {}: {}.\n{}\nDeleting them can't be undone.",
        left.thread,
        left.repo.name,
        left.summary(),
        left.path.display()
    );
    let typed = prompt::input(&format!("Type {} to delete them: ", left.thread))
        .map(|t| t.trim().to_string());
    if typed.as_deref() != Some(left.thread.as_str()) {
        return format!("Kept {}'s notes", left.thread);
    }
    match threads::delete_left_notes(&left.repo, &left.thread) {
        Ok(()) => format!("Deleted {}'s notes", left.thread),
        Err(e) => shown(e),
    }
}

fn open(path: &Path) -> String {
    if obsidian::installed() {
        obsidian::open_vault(path).unwrap_or_else(|e| e)
    } else {
        format!(
            "{}: open that folder as a vault in Obsidian",
            path.display()
        )
    }
}

/// The walks for a view's sizes, in the background.
#[derive(Default)]
struct Walking {
    /// Which view they're for: one more each time one's shown.
    view: u64,
    /// How many are still to come.
    left: usize,
    /// What it is, when they began, and how many there were, for the timing log.
    what: String,
    began: Option<std::time::Instant>,
    walks: usize,
}

impl Walking {
    /// Walk what `tui` has still to come, in the background: each sent back on `sent` as it's
    /// walked.
    fn start(
        &mut self,
        tui: &Tui,
        what: &str,
        sent: &std::sync::mpsc::Sender<(u64, Walk, Option<u64>)>,
    ) {
        let walks = pending(&tui.items);
        self.view += 1;
        self.left = walks.len();
        self.walks = walks.len();
        self.what = what.to_string();
        self.began = Some(std::time::Instant::now());
        if walks.is_empty() {
            return;
        }
        let (view, sent) = (self.view, sent.clone());
        std::thread::spawn(move || {
            bottle_engine::sizes::run(walks, bottle_engine::sizes::walkers(), |walk, size, _| {
                let _ = sent.send((view, walk, size));
            })
        });
    }

    /// One more has come; once they all have, how long they took, if that was slow.
    fn came(&mut self) {
        self.left -= 1;
        if self.left == 0
            && let Some(began) = self.began.take()
        {
            bottle_engine::timing::took(
                &format!(
                    "{}, its sizes: {} walks, {} at once",
                    self.what,
                    self.walks,
                    bottle_engine::sizes::walkers()
                ),
                began.elapsed().as_secs_f64(),
            );
        }
    }
}

/// Show the TUI on this terminal until it's left.
///
/// `c` and `!` leave it too, for what they hand you to be carried on in your own shell, not one
/// under a TUI you can't see: moved there, if shell.sh's function is there to (else `!` isn't
/// offered).
pub fn run(engine: &Engine, current: Option<&Repo>) -> Result<(), String> {
    let mut view = View::starting(current);
    let viewing = |view: &View| -> Result<Tui, String> {
        let mut tui = Tui::new(items(engine, view, current)?);
        tui.up = view.up();
        tui.moves = std::env::var_os(CD_FILE).is_some();
        tui.curate = review::has_curate();
        tui.is_of(view);
        Ok(tui)
    };
    let mut tui = viewing(&view)?;
    // Timed up to when it's drawn: from bottle's start, then from each key that changed it.
    let shown_as = |view: &View| format!("tui: {}", view.title());
    let mut timed = Some(format!("{}, the first view", shown_as(&view)));
    // Its sizes still to come, walked in the background, a few at a time, each sent back with
    // the view it's for: one a key's moved on from is dropped when it comes, its walk let finish.
    let (sent, came) = std::sync::mpsc::channel::<(u64, Walk, Option<u64>)>();
    let mut walking = Walking::default();
    walking.start(&tui, &shown_as(&view), &sent);
    let failed = |e: io::Error| format!("the terminal: {e}");
    let mut screen = bottle_engine::timing::span("terminal", enter).map_err(failed)?;
    // What's left to do once the TUI's gone, if anything.
    enum Then {
        Review(Box<dyn FnOnce() -> Result<(String, PathBuf), String>>),
        Cd(PathBuf),
        Claude(Repo, String),
    }
    let shown = (|| -> Result<Option<Then>, String> {
        loop {
            while let Ok((view_of, walk, size)) = came.try_recv() {
                if view_of == walking.view {
                    walked(&mut tui.items, &walk, size);
                    walking.came();
                }
            }
            bottle_engine::timing::span("draw", || screen.draw(|f| tui.draw(f))).map_err(failed)?;
            if let Some(what) = timed.take() {
                bottle_engine::timing::report(&what);
            }
            // While sizes are to come, a look at the keys now and then, between them.
            if walking.left > 0 && !event::poll(Duration::from_millis(50)).map_err(failed)? {
                continue;
            }
            let read = event::read().map_err(failed);
            bottle_engine::timing::restart();
            let Event::Key(key) = read? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            let status = match tui.press(key) {
                Action::Leave => return Ok(None),
                Action::Nothing => continue,
                Action::Diff(p) => outside(&mut screen, || diff_then_accept(&p)).map_err(failed)?,
                Action::Review(p) => {
                    return Ok(Some(Then::Review(Box::new(move || review_proposal(&p)))));
                }
                // Outside the TUI: opening notes Obsidian doesn't know yet asks whether to
                // restart it, on the terminal.
                Action::Open(path) => outside(&mut screen, || {
                    made(&path).map_or_else(|e| e, |()| open(&path))
                })
                .map_err(failed)?,
                Action::Cd(path) => return Ok(Some(Then::Cd(path))),
                Action::Claude(repo, thread) => return Ok(Some(Then::Claude(repo, thread))),
                Action::Delete(left) => {
                    outside(&mut screen, || delete_left(&left)).map_err(failed)?
                }
                Action::DeleteProposal(p) => {
                    outside(&mut screen, || delete_proposal(&p)).map_err(failed)?
                }
                Action::Rename(repo, thread) => {
                    outside(&mut screen, || rename(engine, &repo, &thread)).map_err(failed)?
                }
                Action::DeleteThread(repo, thread) => {
                    outside(&mut screen, || delete_thread(engine, &repo, &thread))
                        .map_err(failed)?
                }
                Action::Archive(repo, thread) => match archive_paused(engine, &repo, &thread) {
                    Ok(true) => format!("Archived {thread}"),
                    Ok(false) => outside(&mut screen, || archive_thread(engine, &repo, &thread))
                        .map_err(failed)?,
                    Err(e) => outside(&mut screen, || shown(e)).map_err(failed)?,
                },
                Action::Unarchive(repo, thread) => {
                    match threads::unarchive(engine.task(), &repo, &thread) {
                        Ok(t) => {
                            format!("Unarchived {thread}{}", threads::unchanged(&repo, &t))
                        }
                        Err(e) => outside(&mut screen, || shown(e)).map_err(failed)?,
                    }
                }
                Action::Pause(repo, thread) => {
                    outside(&mut screen, || pause_or_resume(engine, &repo, &thread))
                        .map_err(failed)?
                }
                Action::Stop(repo, thread) => {
                    outside(&mut screen, || stop_thread(engine, &repo, &thread)).map_err(failed)?
                }
                Action::ReviewBranch(place, branch) => {
                    return Ok(Some(Then::Review(Box::new(move || {
                        review_branch(&place, &branch)
                    }))));
                }
                Action::DeleteBranch(place, branch) => {
                    outside(&mut screen, || delete_branch(&place, &branch)).map_err(failed)?
                }
                Action::DeleteRemnant(repo, what) => {
                    outside(&mut screen, || delete_remnant(&repo, &what)).map_err(failed)?
                }
                Action::Go(to) => {
                    let from = std::mem::replace(&mut view, to);
                    tui = viewing(&view)?;
                    timed = Some(shown_as(&view));
                    walking.start(&tui, &shown_as(&view), &sent);
                    // Up from a repo or a thread, it's the one chosen.
                    if from.up().as_ref() == Some(&view) {
                        tui.select_way_to(&from);
                    }
                    continue;
                }
            };
            tui.status = status;
            // What it did outside the TUI is its own to be slow: timed is the reloading.
            bottle_engine::timing::restart();
            tui.reload(items(engine, &view, current)?);
            timed = Some(format!("{}, reloaded", shown_as(&view)));
            walking.start(&tui, &shown_as(&view), &sent);
        }
    })();
    leave();
    match shown? {
        None => Ok(()),
        Some(Then::Review(begin)) => {
            let (what, path) = begin()?;
            let doing = match review::has_curate() {
                true => "Reviewing",
                false => "Checked out",
            };
            println!("{doing} {what}, in {}.", path.display());
            if std::env::var_os(CD_FILE).is_some() {
                cd_to(&path)?;
            }
            Ok(())
        }
        Some(Then::Cd(path)) => {
            made(&path)?;
            cd_to(&path)
        }
        Some(Then::Claude(repo, thread)) => claude(engine, &repo, &thread),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bottle_engine::review::Store;
    use bottle_engine::threads::listing::Sidecar;
    use ratatui::backend::TestBackend;

    fn proposal(store: &str, thread: &str, branch: &str, files: &[&str]) -> Proposal {
        Proposal {
            store: Store {
                label: store.into(),
                title: format!("{store} notes"),
                path: format!("/stores/{store}").into(),
            },
            remote: format!("bottle/{thread}"),
            thread: thread.into(),
            branch: branch.into(),
            lane_ref: format!("refs/namespaces/{thread}-out/refs/heads/{branch}"),
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn open(label: &str) -> Item {
        Item::Open {
            label: label.into(),
            path: format!("/open/{label}").into(),
            columns: Vec::new(),
            note: String::new(),
        }
    }

    fn tui() -> Tui {
        Tui::new(vec![
            Item::Heading("To review".into()),
            Item::Proposal(proposal(
                "global",
                "bottle/memory",
                "genie/notes-1",
                &["rules/index.md", "Voice.md"],
            )),
            Item::Proposal(proposal("bottle", "fix-it", "genie/notes-2", &["Build.md"])),
            Item::Heading("Shared notes".into()),
            open("bottle"),
            open("global"),
        ])
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// The TUI as drawn on a terminal `width` by `height`: its rows, as text.
    fn drawn(tui: &mut Tui, width: u16, height: u16) -> Vec<String> {
        let mut screen = Terminal::new(TestBackend::new(width, height)).unwrap();
        screen.draw(|f| tui.draw(f)).unwrap();
        let buffer = screen.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    /// The thread's own size, reading the refs for it alone.
    #[cfg(feature = "integration")]
    fn own_size(repo: &Path, thread: &str) -> Option<u64> {
        let refs = bottle_engine::lanes::Refs::read(repo).ok()?;
        refs.walk(repo, &Lane::of(thread)).size()
    }

    #[test]
    fn a_threads_row_says_where_it_is_and_what_it_has() {
        let shown = |t: &Listed, disks| -> Vec<String> {
            let row = thread_columns(t, Size::Known(Some(1024)), Size::Known(None), disks);
            assert_eq!(row.len() + 1, thread_header(disks).len());
            row.iter().map(Cell::shown).collect()
        };
        let bare = Listed {
            name: "t".into(),
            state: State::Running,
            active: 0.0,
            snapshot: None,
            disks: None,
            runner: "local".into(),
            sidecar: None,
        };
        let row = shown(&bare, false);
        assert_eq!(row[1..4], ["running", "-", ""]);
        assert_eq!(row[6..], ["local", "-"]);
        let usage = |used| Usage { used, size_gib: 64 };
        let with = Listed {
            disks: Some(usage(Some(21 << 30))),
            sidecar: Some(Sidecar {
                runner: Some("box".into()),
                state: Some(State::Running),
                disks: Some(usage(None)),
            }),
            ..bare
        };
        let row = shown(&with, true);
        assert_eq!(row[6..], ["21G/64G", "local", "box (running) ?/64G"]);
    }

    #[test]
    fn it_starts_on_the_first_proposal_and_moves_over_headings() {
        let mut m = tui();
        assert!(matches!(m.selected(), Some(Item::Proposal(p)) if p.branch == "genie/notes-1"));
        for (k, label) in [
            (KeyCode::Char('j'), "genie/notes-2"),
            (KeyCode::Down, "bottle"),
            (KeyCode::Char('j'), "global"),
            (KeyCode::Char('j'), "global"),
            (KeyCode::Char('k'), "bottle"),
            (KeyCode::Up, "genie/notes-2"),
            (KeyCode::Home, "genie/notes-1"),
            (KeyCode::Char('k'), "genie/notes-1"),
            (KeyCode::Char('G'), "global"),
        ] {
            assert_eq!(m.press(key(k)), Action::Nothing);
            let at = match m.selected() {
                Some(Item::Proposal(p)) => p.branch.clone(),
                Some(Item::Open { label, .. }) => label.clone(),
                other => panic!("{other:?}"),
            };
            assert_eq!(at, label);
        }
    }

    #[test]
    fn a_proposal_is_diffed_reviewed_or_opened_and_notes_are_opened() {
        let mut m = tui();
        let first = proposal(
            "global",
            "bottle/memory",
            "genie/notes-1",
            &["rules/index.md", "Voice.md"],
        );
        // Enter only moves between views.
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Nothing);
        assert_eq!(
            m.press(key(KeyCode::Char('d'))),
            Action::Diff(first.clone())
        );
        assert_eq!(
            m.press(key(KeyCode::Char('c'))),
            Action::Review(first.clone())
        );
        assert_eq!(
            m.press(key(KeyCode::Char('x'))),
            Action::Open("/stores/global".into())
        );
        assert_eq!(
            m.press(key(KeyCode::Char('D'))),
            Action::DeleteProposal(first.clone())
        );
        m.press(key(KeyCode::Char('G')));
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Nothing);
        assert_eq!(
            m.press(key(KeyCode::Char('x'))),
            Action::Open("/open/global".into())
        );
        // Only with shell.sh's function there to move your shell.
        assert_eq!(m.press(key(KeyCode::Char('!'))), Action::Nothing);
        m.moves = true;
        assert_eq!(
            m.press(key(KeyCode::Char('!'))),
            Action::Cd("/open/global".into())
        );
        // Notes aren't diffed or reviewed.
        assert_eq!(m.press(key(KeyCode::Char('d'))), Action::Nothing);
        assert_eq!(m.press(key(KeyCode::Char('c'))), Action::Nothing);
    }

    fn left(repo: &str, thread: &str, files: usize) -> Left {
        Left {
            repo: Repo::new(repo, format!("/repos/{repo}")),
            thread: thread.into(),
            path: format!("/left/{thread}").into(),
            files,
            written: None,
        }
    }

    #[test]
    fn a_part_has_a_blank_line_before_it_as_a_table_does() {
        let mut m = Tui::new(vec![
            Item::Heading("Open".into()),
            open("global"),
            Item::Part("Left over".into()),
            open("bottle"),
        ]);
        let rows = drawn(&mut m, 30, 8);
        assert_eq!(rows[3], "│                            │");
        assert_eq!(rows[4], "│  Left over                 │");
    }

    #[test]
    fn what_a_deleted_thread_left_is_opened_or_deleted() {
        let mut m = Tui::new(vec![
            Item::Part("Left by deleted threads".into()),
            Item::Left(left("project", "old-spike", 14)),
            Item::Left(left("other", "try", 1)),
            Item::Heading("Open".into()),
            open("global"),
        ]);
        assert_eq!(
            m.press(key(KeyCode::Char('x'))),
            Action::Open("/left/old-spike".into())
        );
        assert_eq!(
            m.press(key(KeyCode::Char('D'))),
            Action::Delete(left("project", "old-spike", 14))
        );
        m.moves = true;
        assert_eq!(
            m.press(key(KeyCode::Char('!'))),
            Action::Cd("/left/old-spike".into())
        );
        // Nothing else is.
        m.press(key(KeyCode::Char('G')));
        assert_eq!(m.press(key(KeyCode::Char('D'))), Action::Nothing);
        m.press(key(KeyCode::Char('g')));
        m.press(key(KeyCode::Char('g')));
        let rows = drawn(&mut m, 64, 10);
        assert_eq!(
            rows[2],
            "│▸ project  old-spike  14 files                                │"
        );
        assert_eq!(
            rows[3],
            "│  other    try        1 file                                  │"
        );
        assert_eq!(
            rows[8],
            " x open in Obsidian  ·  ! cd there  ·  D delete  ·  q quit"
        );
    }

    #[test]
    fn a_repos_view_goes_up_to_the_global_and_the_global_into_a_repo() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let mut m = Tui::new(vec![
            Item::Go {
                view: View::Global,
                label: "global notes".into(),
                note: "2 proposals to review".into(),
            },
            Item::Heading("Shared notes".into()),
            open("shared notes"),
            Item::Note("No outstanding reviews.".into()),
        ]);
        m.title = "bottle".into();
        m.up = Some(View::Global);
        // What's here comes first, not the way up.
        assert!(matches!(m.selected(), Some(Item::Open { .. })));
        assert_eq!(m.press(key(KeyCode::Char('-'))), Action::Go(View::Global));
        let rows = drawn(&mut m, 50, 12);
        assert_eq!(
            rows[0],
            "┌ Notes · bottle ────────────────────────────────┐"
        );
        assert_eq!(
            rows[1],
            "│  ↑ global notes  2 proposals to review         │"
        );
        m.press(key(KeyCode::Char('g')));
        m.press(key(KeyCode::Char('g')));
        m.press(key(KeyCode::Char('k')));
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Go(View::Global));
        // The global view has no way up, and goes into a repo.
        let mut m = Tui::new(vec![
            open("global notes"),
            Item::Heading("Repos".into()),
            Item::Go {
                view: View::Repo(repo.clone()),
                label: "bottle".into(),
                note: "[current directory], 1 proposal to review".into(),
            },
        ]);
        assert_eq!(m.press(key(KeyCode::Char('-'))), Action::Nothing);
        m.press(key(KeyCode::Char('j')));
        assert_eq!(
            m.press(key(KeyCode::Enter)),
            Action::Go(View::Repo(repo.clone()))
        );
        // Come up from a repo, and it's the one chosen.
        m.press(key(KeyCode::Char('g')));
        m.press(key(KeyCode::Char('g')));
        m.select_way_to(&View::Repo(repo.clone()));
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Go(View::Repo(repo)));
    }

    #[test]
    fn a_branchs_versions_fold_as_vims_folds() {
        let version = |branch: &str, n: u64| Version {
            branch: branch.into(),
            n,
            commit: format!("{n}{}", "0".repeat(39)),
            when: None,
            subject: format!("as it was, {n}"),
        };
        let with = |name: &str, n: u64| Branch {
            versions: (1..=n).map(|n| version(name, n)).collect(),
            ..Branch::named(name, "now")
        };
        let items = vec![
            Item::Branch(with("genie/a", 2)),
            Item::Branch(with("genie/b", 1)),
            Item::Branch(with("genie/c", 0)),
        ];
        let mut m = Tui::new(items.clone());
        let z = |m: &mut Tui, c: char| {
            m.press(key(KeyCode::Char('z')));
            m.press(key(KeyCode::Char(c)))
        };
        let shown = |m: &Tui| -> Vec<String> {
            m.items
                .iter()
                .map(|i| match i {
                    Item::Branch(b) => b.name.clone(),
                    Item::Version(v) => format!("  {} {}", v.branch, v.n),
                    _ => String::new(),
                })
                .collect()
        };
        // Folded at first; za unfolds, newest first, and the row chosen stays chosen.
        assert_eq!(shown(&m), ["genie/a", "genie/b", "genie/c"]);
        assert_eq!(z(&mut m, 'a'), Action::Nothing);
        assert_eq!(
            shown(&m),
            [
                "genie/a",
                "  genie/a 2",
                "  genie/a 1",
                "genie/b",
                "genie/c"
            ]
        );
        assert!(matches!(m.selected(), Some(Item::Branch(b)) if b.name == "genie/a"));
        let rows = drawn(&mut m, 60, 9);
        assert!(
            rows[1].contains("genie/a") && rows[1].contains("▾ 2 versions"),
            "{rows:?}"
        );
        assert!(
            rows[2].contains("version 2") && rows[2].contains("as it was, 2"),
            "{rows:?}"
        );
        // Versions aren't chosen: j goes past them.
        m.press(key(KeyCode::Char('j')));
        assert!(matches!(m.selected(), Some(Item::Branch(b)) if b.name == "genie/b"));
        // zR opens every one, the choice staying on its row; zM closes them all.
        z(&mut m, 'R');
        assert_eq!(shown(&m).len(), 6);
        assert!(matches!(m.selected(), Some(Item::Branch(b)) if b.name == "genie/b"));
        z(&mut m, 'M');
        assert_eq!(shown(&m), ["genie/a", "genie/b", "genie/c"]);
        assert!(matches!(m.selected(), Some(Item::Branch(b)) if b.name == "genie/b"));
        // zo and zc, and nothing on a branch without versions.
        z(&mut m, 'o');
        assert_eq!(shown(&m).len(), 4);
        z(&mut m, 'c');
        assert_eq!(shown(&m).len(), 3);
        m.press(key(KeyCode::Char('j')));
        z(&mut m, 'a');
        assert_eq!(shown(&m).len(), 3);
        // Unfolded stays so through a reload; z alone does nothing else.
        m.press(key(KeyCode::Char('g')));
        m.press(key(KeyCode::Char('g')));
        z(&mut m, 'a');
        m.reload(items);
        assert_eq!(shown(&m).len(), 5);
    }

    #[test]
    fn a_thread_goes_into_its_view_and_its_notes_open() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let thread = View::Thread(repo.clone(), "memory".into());
        let mut m = Tui::new(vec![
            Item::Heading("Threads".into()),
            Item::Thread {
                repo: repo.clone(),
                name: "memory".into(),
                path: Some("/notes/memory".into()),
                columns: Vec::new(),
                state: ThreadIs::Down,
            },
        ]);
        m.up = Some(View::Global);
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Go(thread.clone()));
        assert_eq!(
            m.press(key(KeyCode::Char('x'))),
            Action::Open("/notes/memory".into())
        );
        m.moves = true;
        assert_eq!(
            m.press(key(KeyCode::Char('!'))),
            Action::Cd("/notes/memory".into())
        );
        // In it, up is its repo.
        let mut m = Tui::new(vec![
            Item::Go {
                view: View::Repo(repo.clone()),
                label: "bottle".into(),
                note: String::new(),
            },
            Item::Branch(Branch::named("genie/memory-1", "a commit")),
        ]);
        m.title = thread.title();
        m.up = thread.up();
        assert!(matches!(m.selected(), Some(Item::Branch(_))));
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Nothing);
        assert_eq!(
            m.press(key(KeyCode::Char('D'))),
            Action::DeleteBranch(
                Place {
                    repo: "/r".into(),
                    lane: Lane::of("t")
                },
                "genie/memory-1".into()
            )
        );
        assert_eq!(
            m.press(key(KeyCode::Char('-'))),
            Action::Go(View::Repo(repo))
        );
        let rows = drawn(&mut m, 50, 10);
        assert_eq!(
            rows[0],
            "┌ Notes · bottle · memory ───────────────────────┐"
        );
        assert_eq!(
            rows[1],
            "│  ↑ bottle                                      │"
        );
        assert_eq!(
            rows[2],
            "│▸ genie/memory-1  agent  -    a commit          │"
        );
    }

    #[test]
    fn the_threads_are_a_table_with_bottle_list_s_columns() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let thread = |name: &str, state: &str, active: &str| Item::Thread {
            repo: repo.clone(),
            name: name.into(),
            path: Some(format!("/notes/{name}").into()),
            columns: vec![state.into(), active.into()],
            state: ThreadIs::Down,
        };
        let mut m = Tui::new(vec![
            Item::Table {
                title: "Threads".into(),
                header: vec!["THREAD".into(), "STATE".into(), "ACTIVE".into()],
            },
            thread("memory", "running", "just now"),
            thread("gpu", "paused", "3d ago"),
        ]);
        let rows = drawn(&mut m, 40, 9);
        // First, no blank line above it.
        assert_eq!(rows[1], "│  THREAD  STATE    ACTIVE             │");
        assert_eq!(rows[2], "│▸ memory  running  just now           │");
        assert_eq!(rows[3], "│  gpu     paused   3d ago             │");
        // The archived threads are a table of their own, its columns as wide as its own are.
        m.reload(
            [
                m.items.clone(),
                vec![
                    Item::Table {
                        title: "Archived".into(),
                        header: vec!["ARCHIVED".into(), "SNAPSHOT".into()],
                    },
                    Item::Open {
                        label: "a-much-longer-name".into(),
                        path: "/notes/a".into(),
                        columns: vec!["1.0M".into()],
                        note: String::new(),
                    },
                ],
            ]
            .concat(),
        );
        let rows = drawn(&mut m, 40, 14);
        let rows: Vec<&String> = rows
            .iter()
            .filter(|r| r.contains("THREAD") || r.contains("ARCHIVED") || r.contains("a-much"))
            .collect();
        assert_eq!(
            rows,
            [
                "│  THREAD  STATE    ACTIVE             │",
                "│  ARCHIVED            SNAPSHOT        │",
                "│  a-much-longer-name  1.0M            │",
            ]
        );
    }

    /// A size is drawn as "…" until it's walked, then filled in, and `/` never finds one.
    #[test]
    fn sizes_come_later_and_arent_searched() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let walk = |n: &str| Walk::Git {
            repo: "/repos/bottle".into(),
            revs: vec![n.into()],
            excluded: Vec::new(),
        };
        let thread = |name: &str, git: Size| Item::Thread {
            repo: repo.clone(),
            name: name.into(),
            path: None,
            columns: vec![
                Cell::Quiet("1.5M 2d ago".into()),
                Cell::Size(git),
                Cell::Text("running".into()),
            ],
            state: ThreadIs::Down,
        };
        let mut m = Tui::new(vec![
            Item::Table {
                title: "Threads".into(),
                header: ["THREAD", "SNAPSHOT", "GIT", "STATE"]
                    .map(String::from)
                    .to_vec(),
            },
            thread("memory", Size::Pending(walk("a"))),
            thread("gpu", Size::Pending(walk("b"))),
            thread("twin", Size::Pending(walk("a"))),
        ]);
        // Each walk once, in their order.
        assert_eq!(pending(&m.items), [walk("a"), walk("b")]);
        let rows = drawn(&mut m, 50, 10);
        assert_eq!(
            rows[2],
            "│▸ memory  1.5M 2d ago  …    running             │"
        );
        walked(&mut m.items, &walk("a"), Some(3 << 20));
        assert_eq!(pending(&m.items), [walk("b")]);
        let rows = drawn(&mut m, 50, 10);
        assert_eq!(
            rows[2],
            "│▸ memory  1.5M 2d ago  3.0M  running            │"
        );
        assert_eq!(
            rows[4],
            "│  twin    1.5M 2d ago  3.0M  running            │"
        );
        // Its text is searched, its sizes aren't.
        for (search, found) in [("running", true), ("3.0M", false), ("1.5M", false)] {
            m.status.clear();
            m.searched = search.into();
            m.find(false);
            assert_eq!(
                !m.status.starts_with("Pattern not found"),
                found,
                "{search}"
            );
        }
    }

    /// The thread you were last in is where you're usually going, so it starts chosen, below
    /// the shared notes.
    #[test]
    fn a_repos_view_starts_on_its_first_thread() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let m = Tui::new(vec![
            Item::Go {
                view: View::Global,
                label: "global notes".into(),
                note: String::new(),
            },
            Item::Heading("Shared notes".into()),
            open("shared notes"),
            Item::Note("No outstanding reviews.".into()),
            Item::Table {
                title: "Threads".into(),
                header: vec!["THREAD".into()],
            },
            Item::Thread {
                repo: repo.clone(),
                name: "memory".into(),
                path: None,
                columns: Vec::new(),
                state: ThreadIs::Down,
            },
            Item::Thread {
                repo,
                name: "gpu".into(),
                path: None,
                columns: Vec::new(),
                state: ThreadIs::Down,
            },
        ]);
        assert!(matches!(m.selected(), Some(Item::Thread { name, .. }) if name == "memory"));
    }

    /// A thread's lanes in a real repo: each branch as the thread view gives it.
    #[test]
    fn lane_branches_say_how_the_lanes_differ() {
        use crate::tempdir::{self, git as g};
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("project"));
        let repo = Repo::new("project", &path);
        let p = path.to_str().unwrap();
        let git = |args: &[&str]| g(&[&["-C", p], args].concat());
        let commit = |message: &str, file: &str, size: usize| {
            std::fs::write(path.join(file), "x".repeat(size)).unwrap();
            git(&["add", file]);
            git(&["commit", "-q", "-m", message]);
            git(&["rev-parse", "HEAD"])
        };
        let main = git(&["rev-parse", "HEAD"]);
        let one = commit("one", "a", 10);
        let two = commit("two", "b", 20);
        git(&["switch", "-q", "--orphan", "other"]);
        let other = commit("elsewhere", "c", 50_000);
        git(&["switch", "-q", "main"]);
        git(&["reset", "-q", "--hard", &main]);
        git(&["branch", "-f", "mine", &one]);
        let lane = |direction: &str, name: &str, commit: &str| {
            git(&[
                "update-ref",
                &format!("refs/namespaces/t-{direction}/refs/heads/{name}"),
                commit,
            ]);
        };
        lane("out", "same-1", &one);
        lane("in", "same-1", &one);
        lane("out", "ahead-1", &two);
        lane("in", "ahead-1", &one);
        lane("out", "behind-1", &one);
        lane("in", "behind-1", &two);
        lane("out", "far-1", &other);
        lane("in", "far-1", &one);
        lane("out", "agents", &two);
        lane("in", "yours", &one);
        git(&["branch", "-D", "-q", "other"]);
        // As fetched: your copy of it keeps nothing of its own.
        git(&["update-ref", "refs/remotes/bottle/t/far-1", &other]);
        // Drawn without its sizes, each still to come.
        let mut items = thread_items(&repo, "t").unwrap();
        assert!(items.iter().all(|i| match i {
            Item::Branch(b) => matches!(b.size, Size::Pending(_)),
            _ => true,
        }));
        walk_all(&mut items);
        let known = |s: &Size| match s {
            Size::Known(Some(n)) => *n,
            other => panic!("{other:?}"),
        };
        let branches: std::collections::BTreeMap<String, Branch> = items
            .into_iter()
            .filter_map(|i| match i {
                Item::Branch(b) => Some((b.name.clone(), b)),
                _ => None,
            })
            .collect();
        let said = |name: &str| {
            let b = &branches[name];
            (b.lanes.as_str(), b.local.join(" "), b.out)
        };
        assert_eq!(said("same-1"), ("both", "mine".into(), true));
        assert_eq!(said("ahead-1"), ("agent 1 ahead", "mine@user".into(), true));
        assert_eq!(
            said("behind-1"),
            ("agent 1 behind", "mine@agent".into(), true)
        );
        assert_eq!(said("far-1"), ("unrelated", "mine@user".into(), true));
        assert_eq!(said("agents"), ("agent", String::new(), true));
        assert_eq!(said("yours"), ("user", "mine".into(), false));
        // Only far-1 has what no other ref has: the commit elsewhere, its tree, and its 50K file.
        assert!(known(&branches["far-1"].size) > 0);
        for name in ["same-1", "ahead-1", "behind-1", "agents", "yours"] {
            assert_eq!(known(&branches[name].size), 0, "{name}");
        }
        assert_eq!(branches["far-1"].subject, "elsewhere");
        // The thread's, as the repo's view has it, is far-1's and two, which no branch has alone.
        let far = known(&branches["far-1"].size);
        let all = own_size(&path, "t").unwrap();
        assert!(all > far, "{all} {far}");
        // Another thread's lanes keep what they share, t-2's too, whose name starts as t's does.
        lane("2-out", "copy", &other);
        assert_eq!(own_size(&path, "t"), Some(all - far));
        // Your own branch of it at its head, of its name or tracking it, counts as going with
        // it: far-1 holds as much as before. Another of yours there keeps what it has.
        git(&[
            "update-ref",
            "-d",
            "refs/namespaces/t-2-out/refs/heads/copy",
        ]);
        git(&["branch", "far-1", &other]);
        git(&["branch", "tracking", &other]);
        git(&["remote", "add", "bottle/t", "/nowhere"]);
        git(&["config", "branch.tracking.remote", "bottle/t"]);
        git(&["config", "branch.tracking.merge", "refs/heads/far-1"]);
        let far_size = |p: &Path| {
            let mut items = thread_items(&Repo::new("project", p), "t").unwrap();
            walk_all(&mut items);
            items.into_iter().find_map(|i| match i {
                Item::Branch(b) if b.name == "far-1" => Some((b.local, known(&b.size))),
                _ => None,
            })
        };
        assert_eq!(
            far_size(&path),
            Some((
                vec![
                    "far-1@agent".into(),
                    "tracking@agent".into(),
                    "mine@user".into()
                ],
                far
            ))
        );
        // The thread's counts them as going with it too.
        assert_eq!(own_size(&path, "t"), Some(all));
        git(&["branch", "keep", &other]);
        assert_eq!(far_size(&path).unwrap().1, 0);
        assert_eq!(own_size(&path, "t"), Some(all - far));
        git(&["branch", "-D", "-q", "keep"]);
        // Checked out, it goes with it all the same: HEAD's no ref of its own.
        git(&["switch", "-q", "far-1"]);
        let mut checked_out = thread_items(&repo, "t").unwrap();
        walk_all(&mut checked_out);
        let far_1 = checked_out.iter().find_map(|i| match i {
            Item::Branch(b) if b.name == "far-1" => Some(known(&b.size)),
            _ => None,
        });
        assert_eq!(far_1, Some(far));
        assert_eq!(own_size(&path, "t"), Some(all));
    }

    #[test]
    fn a_lane_of_another_repos_thread_is_read_folded_and_deleted_as_its_own() {
        use crate::tempdir::{self, git as g};
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("tool"));
        let p = path.to_str().unwrap();
        let git = |args: &[&str]| g(&[&["-C", p], args].concat());
        let at = |lane: Lane| Place {
            repo: path.clone(),
            lane,
        };
        // The repo's own thread t and another repo's of the name have a branch of one name, each
        // with a version, and a branch of yours that tracks it.
        let (own, other) = (at(Lane::of("t")), at(Lane::of_repos("app-1234", "t")));
        for (place, mine) in [(&own, "mine"), (&other, "theirs")] {
            git(&["commit", "-q", "--allow-empty", "-m", mine]);
            let head = git(&["rev-parse", "HEAD"]);
            let ns = place.lane.out();
            git(&["update-ref", &place.lane.head("out", "genie/x"), &head]);
            let version = format!("refs/namespaces/{ns}/refs/versions/genie/x/1");
            git(&["update-ref", &version, &format!("{head}~1")]);
            git(&["branch", mine, &head]);
            git(&[
                "config",
                &format!("branch.{mine}.remote"),
                place.lane.remote(),
            ]);
            git(&[
                "config",
                &format!("branch.{mine}.merge"),
                "refs/heads/genie/x",
            ]);
        }
        // main moves on, so it's at neither.
        git(&["commit", "-q", "--allow-empty", "-m", "later"]);
        let branch = |place: &Place| {
            let mut found = lane_items(place, None).unwrap();
            assert_eq!(found.len(), 1, "{found:?}");
            let Item::Branch(b) = found.remove(0) else {
                panic!("a branch")
            };
            b
        };
        let (a, b) = (branch(&own), branch(&other));
        assert_eq!(
            (&a.subject[..], &a.local[..]),
            ("mine", &["mine".into()][..])
        );
        assert_eq!(
            (&b.subject[..], &b.local[..]),
            ("theirs", &["theirs".into()][..])
        );
        // Side by side, each is itself: unfolding or deleting one is not the other.
        let mut tui = Tui::new(vec![Item::Branch(a), Item::Branch(b)]);
        tui.state.select(Some(1));
        tui.press(key(KeyCode::Char('z')));
        tui.press(key(KeyCode::Char('a')));
        assert!(matches!(
            tui.items[..],
            [Item::Branch(_), Item::Branch(_), Item::Version(_)]
        ));
        let Action::DeleteBranch(place, name) = tui.press(key(KeyCode::Char('D'))) else {
            panic!("D deletes it")
        };
        assert_eq!((&place, &name[..]), (&other, "genie/x"));
        let plan = threads::Plan::read(&place, &name).unwrap();
        assert_eq!(plan.locals, ["theirs"]);
        threads::delete_branch(&place, &plan, false).unwrap();
        assert!(
            lane_items(&other, None)
                .unwrap()
                .iter()
                .all(|i| matches!(i, Item::Note(_)))
        );
        assert_eq!(branch(&own).local, ["mine"]);
        assert_eq!(git(&["branch", "--list", "theirs"]), "");
    }

    #[test]
    fn a_thread_that_works_in_other_repos_has_each_ones_under_its_name() {
        use crate::tempdir::{self, git as g};
        let env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        tempdir::set(
            &env,
            "BOTTLE_HOME",
            tmp.path().join("home").to_str().unwrap(),
        );
        let (app, tool) = (
            tempdir::repo(&tmp.path().join("app")),
            tempdir::repo(&tmp.path().join("tool")),
        );
        let repo = Repo::new("app", &app);
        let far = Lane::of_repos(&repo.key(), "t");
        for (path, lane, branch) in [(&app, Lane::of("t"), "genie/a"), (&tool, far, "genie/b")] {
            let p = path.to_str().unwrap();
            g(&["-C", p, "update-ref", &lane.head("out", branch), "HEAD"]);
            // Yours of one gone from its lane.
            g(&["-C", p, "branch", "was"]);
            g(&["-C", p, "config", "branch.was.remote", lane.remote()]);
            g(&[
                "-C",
                p,
                "config",
                "branch.was.merge",
                "refs/heads/genie/gone",
            ]);
        }
        let slot = repo.directory().join("t").join("1");
        std::fs::create_dir_all(&slot).unwrap();
        std::os::unix::fs::symlink("1", slot.with_file_name("current")).unwrap();
        let gone = tmp.path().join("gone");
        let record = serde_json::json!({
            "name": "t", "bottle": "b", "created": 0.0, "base": null, "broker": false,
            "settings": {}, "sidecar": null,
            "repos": [
                {"path": "/workspace/tool", "repo": tool, "notes": "/repo-notes/tool"},
                {"path": "/workspace/gone", "repo": gone, "notes": "/repo-notes/gone"},
            ],
        });
        std::fs::write(slot.join("thread.json"), record.to_string()).unwrap();
        let said: Vec<String> = thread_items(&repo, "t")
            .unwrap()
            .iter()
            .skip(1)
            .map(|i| match i {
                Item::Branch(b) => b.name.clone(),
                Item::Remnant(r) => r.label.clone(),
                other => other.text(),
            })
            .collect();
        let missing = format!("It isn't at {} any more.", gone.display());
        assert_eq!(
            said,
            [
                "app",
                "genie/a",
                "Beside its lanes in app",
                "was",
                "tool",
                "genie/b",
                "Beside its lanes in tool",
                "was",
                "gone",
                &missing,
            ]
        );
    }

    #[test]
    fn c_is_said_to_check_out_without_curate() {
        let mut m = Tui::new(vec![Item::Branch(Branch::named("genie/x", "a change"))]);
        assert!(m.keys().contains(&("c", "review in curate")));
        m.curate = false;
        assert!(m.keys().contains(&("c", "check out")));
    }

    #[test]
    fn another_repos_threads_branch_isnt_gone_into_and_has_its_claude() {
        let app = (Repo::new("app", "/app"), "fix-it".to_string());
        let mut m = Tui::new(vec![Item::Branch(Branch {
            from: Some(Theirs {
                label: "app/fix-it".into(),
                thread: Some(app.clone()),
            }),
            ..Branch::named("genie/x", "for the tool")
        })]);
        assert!(!m.keys().iter().any(|(key, _)| *key == "enter"));
        assert_eq!(m.press(key(KeyCode::Enter)), Action::Nothing);
        assert_eq!(
            m.press(key(KeyCode::Char('a'))),
            Action::Claude(app.0, app.1)
        );
    }

    #[test]
    fn a_threads_view_has_everything_of_its_in_the_repo() {
        use crate::tempdir::{self, git as g};
        let _env = tempdir::isolated();
        let tmp = tempdir::Dir::new();
        let path = tempdir::repo(&tmp.path().join("project"));
        let repo = Repo::new("project", &path);
        let p = path.to_str().unwrap();
        let git = |args: &[&str]| g(&[&["-C", p], args].concat());
        let commit = |on: &str, message: &str| {
            git(&["switch", "-q", on]);
            git(&["commit", "-q", "--allow-empty", "-m", message]);
            git(&["rev-parse", "HEAD"])
        };
        let tracks = |branch: &str, of: &str| {
            git(&["config", &format!("branch.{branch}.remote"), "bottle/t"]);
            git(&[
                "config",
                &format!("branch.{branch}.merge"),
                &format!("refs/heads/{of}"),
            ]);
        };
        let lane = |direction: &str, name: &str, commit: &str| {
            git(&[
                "update-ref",
                &format!("refs/namespaces/t-{direction}/refs/heads/{name}"),
                commit,
            ]);
        };
        // genie/t-1, the agent's, and yours of it moved on.
        git(&["branch", "genie/t-1"]);
        let agents = commit("genie/t-1", "agent's");
        lane("out", "genie/t-1", &agents);
        git(&["branch", "mine", &agents]);
        tracks("mine", "genie/t-1");
        commit("mine", "mine on it");
        // genie/t-2: yours handed it diverged, but on your feature branch, which stays.
        git(&["switch", "-q", "main"]);
        git(&["branch", "feature"]);
        let handed = commit("feature", "handed");
        git(&["switch", "-q", "main"]);
        let other = commit("main", "agent's other");
        lane("out", "genie/t-2", &other);
        lane("in", "genie/t-2", &handed);
        // A branch of yours of one gone from its lanes.
        git(&["branch", "was", "main~1"]);
        tracks("was", "genie/t-0");
        git(&["switch", "-q", "main"]);
        let items = thread_items(&repo, "t").unwrap();
        let branch = |name: &str| {
            items
                .iter()
                .find_map(|i| match i {
                    Item::Branch(b) if b.name == name => Some(b.clone()),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(branch("genie/t-1").local, ["genie/t-1", "mine moved on 1"]);
        assert!(!branch("genie/t-1").review);
        let place = Place {
            repo: repo.path.clone(),
            lane: Lane::of("t"),
        };
        let plan = threads::Plan::read(&place, "genie/t-2").unwrap();
        assert_eq!(plan.your_lane, threads::YourLane::Goes);
        // Yours of genie/t-1 at its head goes with it; the one moved on stays.
        let plan = threads::Plan::read(&place, "genie/t-1").unwrap();
        assert_eq!(plan.locals, ["genie/t-1"]);
        let beside: Vec<(String, String)> = items
            .iter()
            .skip_while(|i| *i != &Item::Part("Beside its lanes".into()))
            .filter_map(|i| match i {
                Item::Remnant(r) => Some((r.label.clone(), r.note.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            beside,
            [(
                "was".to_string(),
                "your branch of genie/t-0, gone".to_string()
            )]
        );
    }

    #[test]
    fn braces_move_between_sections() {
        let branch = |name: &str| Item::Branch(Branch::named(name, ""));
        let mut m = Tui::new(vec![
            Item::Heading("genie/b".into()),
            branch("genie/b-2"),
            branch("genie/b-1"),
            Item::Heading("genie/a".into()),
            branch("genie/a-1"),
            Item::Heading("No feature".into()),
            branch("scratch"),
        ]);
        let at = |m: &Tui| match m.selected() {
            Some(Item::Branch(b)) => b.name.clone(),
            other => panic!("{other:?}"),
        };
        // As vim's paragraphs: } to this section's end, then the next's; { to its start, then the
        // previous's.
        for (k, to) in [
            ('}', "genie/b-1"),
            ('}', "genie/a-1"),
            ('}', "scratch"),
            ('}', "scratch"),
            ('{', "genie/a-1"),
            ('{', "genie/b-2"),
            ('{', "genie/b-2"),
        ] {
            m.press(key(KeyCode::Char(k)));
            assert_eq!(at(&m), to, "after {k}");
        }
        m.press(key(KeyCode::Char('j')));
        m.press(key(KeyCode::Char('{')));
        assert_eq!(at(&m), "genie/b-2");
        // G and gg; g alone does nothing.
        m.press(key(KeyCode::Char('G')));
        assert_eq!(at(&m), "scratch");
        m.press(key(KeyCode::Char('g')));
        assert_eq!(at(&m), "scratch");
        m.press(key(KeyCode::Char('g')));
        assert_eq!(at(&m), "genie/b-2");
        // A page, as the list shows: here, three rows.
        m.page = 3;
        let control = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        m.press(control('f'));
        assert_eq!(at(&m), "genie/a-1");
        // Half of three is a row: a heading's in the way, so past it.
        m.press(control('d'));
        assert_eq!(at(&m), "scratch");
        m.press(control('b'));
        assert_eq!(at(&m), "genie/a-1");
        m.press(control('u'));
        assert_eq!(at(&m), "genie/b-1");
    }

    #[test]
    fn slash_searches_and_n_and_n_find_again_around_the_ends() {
        let mut m = Tui::new(vec![
            Item::Heading("Notes".into()),
            open("shared notes"),
            open("memory"),
            open("gpu"),
            open("memory-old"),
        ]);
        let label = |m: &Tui| match m.selected() {
            Some(Item::Open { label, .. }) => label.clone(),
            other => panic!("{other:?}"),
        };
        for c in "/mem".chars() {
            m.press(key(KeyCode::Char(c)));
        }
        // Typing a search is just that: no key does what it would.
        assert_eq!(label(&m), "shared notes");
        m.press(key(KeyCode::Enter));
        assert_eq!(label(&m), "memory");
        m.press(key(KeyCode::Char('n')));
        assert_eq!(label(&m), "memory-old");
        m.press(key(KeyCode::Char('n')));
        assert_eq!(label(&m), "memory");
        m.press(key(KeyCode::Char('N')));
        assert_eq!(label(&m), "memory-old");
        // Case counts, as in vim; nothing found is said, and nothing moves.
        for c in "/MEM".chars() {
            m.press(key(KeyCode::Char(c)));
        }
        m.press(key(KeyCode::Enter));
        assert_eq!(label(&m), "memory-old");
        assert_eq!(m.status, "Pattern not found: MEM");
        // Esc leaves a search untyped.
        m.press(key(KeyCode::Char('/')));
        m.press(key(KeyCode::Esc));
        assert_eq!(m.press(key(KeyCode::Char('q'))), Action::Leave);
    }

    #[test]
    fn r_renames_a_thread() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let mut m = Tui::new(vec![
            Item::Heading("Threads".into()),
            Item::Thread {
                repo: repo.clone(),
                name: "memory".into(),
                path: Some("/notes/memory".into()),
                columns: Vec::new(),
                state: ThreadIs::Down,
            },
        ]);
        assert_eq!(
            m.press(key(KeyCode::Char('R'))),
            Action::Rename(repo, "memory".into())
        );
    }

    #[test]
    fn a_attaches_to_claude_in_a_thread() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let thread = |name: &str| Item::Thread {
            repo: repo.clone(),
            name: name.into(),
            path: Some(format!("/notes/{name}").into()),
            columns: Vec::new(),
            state: ThreadIs::Down,
        };
        // On a thread's row, in a repo's view.
        let mut m = Tui::new(vec![
            Item::Heading("Threads".into()),
            thread("memory"),
            Item::Heading("Archived".into()),
            Item::Open {
                label: "old  archived 3 days ago".into(),
                path: "/notes/old".into(),
                columns: Vec::new(),
                note: String::new(),
            },
        ]);
        assert_eq!(
            m.press(key(KeyCode::Char('a'))),
            Action::Claude(repo.clone(), "memory".into())
        );
        // Said on the row, in an 80-column terminal, with every other key it has, on two lines.
        m.moves = true;
        let rows = drawn(&mut m, 80, 8);
        assert_eq!(
            rows[5],
            " enter go in  ·  a claude  ·  x Obsidian  ·  ! cd there  ·  R rename"
        );
        assert_eq!(rows[6], " D delete  ·  A archive  ·  P resume  ·  q quit");
        // Anywhere else in a view that's no thread's, nothing.
        m.press(key(KeyCode::Char('G')));
        assert_eq!(m.press(key(KeyCode::Char('a'))), Action::Nothing);
        // Anywhere in a thread's view, its thread, the way up included.
        let mut m = Tui::new(vec![
            Item::Go {
                view: View::Repo(repo.clone()),
                label: "bottle".into(),
                note: String::new(),
            },
            Item::Note("No branches".into()),
        ]);
        m.thread = Some((repo.clone(), "fix-it".into()));
        assert_eq!(
            m.press(key(KeyCode::Char('a'))),
            Action::Claude(repo, "fix-it".into())
        );
    }

    #[test]
    fn a_threads_row_is_deleted_archived_and_paused_and_an_archived_one_deleted_or_brought_back() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let thread = |name: &str, state: &str| Item::Thread {
            repo: repo.clone(),
            name: name.into(),
            path: Some(format!("/notes/{name}").into()),
            columns: vec![Cell::Text("just now".into()), Cell::Text(state.into())],
            state: if state == "running" {
                ThreadIs::Running
            } else {
                ThreadIs::Down
            },
        };
        let archived = |name: &str, notes: bool| Item::Thread {
            state: ThreadIs::Archived,
            repo: repo.clone(),
            name: name.into(),
            path: notes.then(|| format!("/notes/{name}").into()),
            columns: vec![Cell::Text("3d ago".into())],
        };
        let mut m = Tui::new(vec![
            Item::Go {
                view: View::Global,
                label: "global".into(),
                note: String::new(),
            },
            thread("memory", "running"),
            thread("gpu", "paused"),
            archived("old", true),
            archived("older", false),
        ]);
        // Chosen first: the first thread, past the way up.
        let on = |m: &mut Tui, k: char| m.press(key(KeyCode::Char(k)));
        let (bottle, name) = (|| repo.clone(), |n: &str| n.to_string());
        assert_eq!(
            on(&mut m, 'D'),
            Action::DeleteThread(bottle(), name("memory"))
        );
        assert_eq!(on(&mut m, 'A'), Action::Archive(bottle(), name("memory")));
        assert_eq!(on(&mut m, 'P'), Action::Pause(bottle(), name("memory")));
        // Running, P pauses it; paused, it resumes it.
        assert!(drawn(&mut m, 120, 8)[6].contains("P pause"));
        // S stops it, and there's nothing to stop of one that isn't running.
        assert_eq!(on(&mut m, 'S'), Action::Stop(bottle(), name("memory")));
        assert!(drawn(&mut m, 120, 8)[6].contains("S stop"));
        m.press(key(KeyCode::Char('j')));
        assert!(drawn(&mut m, 120, 8)[6].contains("P resume"));
        assert_eq!(on(&mut m, 'S'), Action::Nothing);
        // An archived one's: D deletes it, A brings it back, and there's no P.
        m.press(key(KeyCode::Char('j')));
        assert_eq!(on(&mut m, 'D'), Action::DeleteThread(bottle(), name("old")));
        assert_eq!(on(&mut m, 'A'), Action::Unarchive(bottle(), name("old")));
        assert_eq!(on(&mut m, 'P'), Action::Nothing);
        assert_eq!(on(&mut m, 'x'), Action::Open("/notes/old".into()));
        assert_eq!(
            drawn(&mut m, 80, 8)[6],
            " enter go in  ·  x Obsidian  ·  D delete  ·  A unarchive  ·  q quit"
        );
        // Without notes, only those.
        m.press(key(KeyCode::Char('j')));
        assert_eq!(
            on(&mut m, 'D'),
            Action::DeleteThread(bottle(), name("older"))
        );
        assert_eq!(on(&mut m, 'x'), Action::Nothing);
        assert_eq!(
            drawn(&mut m, 80, 8)[6],
            " enter go in  ·  D delete  ·  A unarchive  ·  q quit"
        );
        // Not on the way up, which is no thread.
        m.press(key(KeyCode::Char('g')));
        m.press(key(KeyCode::Char('g')));
        for k in ['D', 'A', 'P', 'S'] {
            assert_eq!(on(&mut m, k), Action::Nothing);
        }
    }

    #[test]
    fn a_row_does_what_its_keys_say_and_nothing_else() {
        let repo = Repo::new("bottle", "/repos/bottle");
        let thread = |state: ThreadIs, notes: bool| Item::Thread {
            repo: repo.clone(),
            name: "memory".into(),
            path: notes.then(|| "/notes/memory".into()),
            columns: Vec::new(),
            state,
        };
        let mut branch = Branch::named("genie/x", "x");
        branch.out = true;
        let mut m = Tui::new(vec![
            Item::Go {
                view: View::Global,
                label: "global".into(),
                note: String::new(),
            },
            Item::Proposal(proposal("global", "memory", "genie/x", &[])),
            open("global"),
            thread(ThreadIs::Running, true),
            thread(ThreadIs::Down, true),
            Item::Branch(branch),
            Item::Branch(Branch::named("theirs", "only yours")),
            Item::Left(left("bottle", "old", 1)),
            thread(ThreadIs::Archived, false),
        ]);
        m.up = Some(View::Global);
        for (moves, of) in [(false, None), (true, Some((repo, "gpu".to_string())))] {
            (m.moves, m.thread) = (moves, of);
            for row in m.choosable().collect::<Vec<_>>() {
                m.state.select(Some(row));
                let said: Vec<&str> = m.keys().iter().map(|(k, _)| *k).collect();
                for k in ["enter", "a", "c", "d", "x", "!", "R", "D", "A", "P"] {
                    let code = match k {
                        "enter" => KeyCode::Enter,
                        k => KeyCode::Char(k.chars().next().unwrap()),
                    };
                    let does = m.press(key(code)) != Action::Nothing;
                    assert_eq!(does, said.contains(&k), "{k} on row {row} of {said:?}");
                }
            }
        }
    }

    #[test]
    fn keys_that_dont_fit_go_on_the_next_row() {
        // A leading space, then each key with a gap of 5 before it.
        assert_eq!(key_rows(&[10, 10, 10], 80), [vec![0, 1, 2]]);
        assert_eq!(key_rows(&[10, 10, 10], 26), [vec![0, 1], vec![2]]);
        assert_eq!(key_rows(&[10, 10, 10], 25), [vec![0], vec![1], vec![2]]);
        // One wider than the line still has a row.
        assert_eq!(key_rows(&[30, 5], 20), [vec![0], vec![1]]);
        assert!(key_rows(&[], 80).is_empty());
    }

    #[test]
    fn q_esc_or_control_c_leave() {
        let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        for k in [key(KeyCode::Char('q')), key(KeyCode::Esc), control_c] {
            assert_eq!(tui().press(k), Action::Leave);
        }
    }

    #[test]
    fn it_draws_proposals_in_columns_marking_a_change_to_rules() {
        let mut m = tui();
        m.status = "Accepted genie/notes-0 from t into global notes".into();
        assert_eq!(
            drawn(&mut m, 84, 13),
            [
                "┌ Notes ───────────────────────────────────────────────────────────────────────────┐",
                "│  To review                                                                       │",
                "│▸ global  bottle/memory  genie/notes-1  2 files  rules/                           │",
                "│  bottle  fix-it         genie/notes-2  1 file                                    │",
                "│  Shared notes                                                                    │",
                "│  bottle                                                                          │",
                "│  global                                                                          │",
                "│                                                                                  │",
                "│                                                                                  │",
                "│                                                                                  │",
                "└──────────────────────────────────────────────────────────────────────────────────┘",
                " d diff, then accept  ·  c review in curate  ·  x open  ·  D delete  ·  q quit",
                " Accepted genie/notes-0 from t into global notes",
            ]
        );
    }

    #[test]
    fn nothing_to_review_and_nothing_chosen_on_a_note() {
        let mut m = Tui::new(vec![
            Item::Heading("To review".into()),
            Item::Note("No outstanding reviews.".into()),
            Item::Heading("Shared notes".into()),
            open("global"),
        ]);
        assert!(matches!(m.selected(), Some(Item::Open { .. })));
        m.press(key(KeyCode::Char('k')));
        assert!(matches!(m.selected(), Some(Item::Open { .. })));
        let rows = drawn(&mut m, 50, 9);
        assert_eq!(
            rows[2],
            "│  No outstanding reviews.                       │"
        );
        assert_eq!(
            rows[4],
            "│▸ global                                        │"
        );
        assert_eq!(rows[7], " x open in Obsidian  ·  q quit");
    }

    #[test]
    fn reloading_keeps_the_choice_near_where_it_was() {
        let mut m = tui();
        m.press(key(KeyCode::Char('j')));
        // The first, accepted, gone: the choice is on what's now there.
        m.reload(vec![
            Item::Heading("To review".into()),
            Item::Proposal(proposal("bottle", "fix-it", "genie/notes-2", &["Build.md"])),
            Item::Heading("Open".into()),
            open("global"),
        ]);
        assert!(matches!(m.selected(), Some(Item::Open { .. })));
    }

    #[test]
    fn without_a_terminal_it_lists() {
        assert_eq!(
            listing(&tui().items),
            "To review\nglobal\tbottle/memory\tgenie/notes-1\t2 files, rules/\n\
             bottle\tfix-it\tgenie/notes-2\t1 file\nShared notes\nbottle\t/open/bottle\n\
             global\t/open/global\n"
        );
    }
}
