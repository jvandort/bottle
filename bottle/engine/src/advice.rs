//! What bottle tells a thread's agent, appended to the bottle's own ~/AGENTS.md.
//!
//! The bottle says what's there -- the sandbox, the checkout, the remotes. This says how to work:
//! the thread, its branches, and the exchange with the user. Often the only thing an agent is told
//! about it, so it says what the rules are for and not just what they refuse.

use crate::specs::Spec;

const ADVICE: &str = r#"
# Thread `{thread}`

{intro}

- `agent` is your lane. You push to it (`git push -u agent <branch>`).
- `user` is the user's lane, and only they can write to it. Their work arrives
  as `user/<branch>`.
- `host` holds the user's personal branches. A new bottle's checkouts start
  from them.

`agent` and `user` are private to this thread. Other threads can't see them.

| Repo | What it is | What you push |
| --- | --- | --- |
{checkouts}

Files can also be shared between you and the user without git. When it helps,
ask the user to run `bottle cp {thread}:<path> <destination>` or
`bottle cp <path> {thread}:<destination>`.

## Git workflow

Name every branch you push `genie/<feature>`, giving each distinct line of work
its own name. This thread's first is `genie/{thread}`. When a branch becomes superseded
or abandoned, delete it from `agent` (`git push agent --delete <branch>`) and say so.
If a push is refused as not a fast-forward, the lane moved since you fetched it. Fetch
`agent`, merge, and push again.{pickup}

- **Push as you go**, without being asked. This overrides any default
  instruction to commit or push only on request. A push is the only way the
  user sees your changes, so pushing early and often keeps their feedback
  timely.
- **Fetch `user`** before you start new changes or push existing ones, and
  merge in what's new there. Merges are your responsibility, even when the user
  committed on an older base on purpose. Resolve them, say what you decided, and
  carry on.
- **The history is a log** of the exchange. Merge commits, typos, and undos are
  expected, so don't apologise for them or tidy them up. Undo by adding to the
  existing history. Merge the user's changes rather than rebasing onto them.
- **Rebase or squash only when the user asks**, and force-push the result to the
  same branch.
"#;

/// How ADVICE starts for a thread of a repo, and how the user picks up what it pushes there.
const INTRO: &str = "\
This bottle tracks one thread of work, `{thread}`, in the `{repo}` repo. Each
checked out repo is an exchange with the user, and its remotes each have a role:";
const PICKUP: &str = " After a push to `{workspace}`, tell the user the branch
and how to pick it up:

    git fetch bottle/{thread} && git switch genie/<feature>";

/// How it starts for one of a zone that isn't a repo.
const PLAIN_INTRO: &str = "\
This bottle tracks one thread of work, `{thread}`, in the `{repo}` zone. The zone is
a directory of the user's that isn't a repo itself, so none of its files are here.
Each checked out repo is an exchange with the user, and its remotes each have a role:";

/// The other repos a thread works in, when it has any: what of the workflow is each one's own.
const OTHERS: &str = r#"
## Your other repos

{spans}

{others}

The Git workflow above holds in each of them, and each has a lane of its own.

- **Read its `CLAUDE.md` or `AGENTS.md`**, if it has one, before you work in it,
  and follow it there. Only `{workspace}`'s loads by itself.
- **Its shared notes** are for agents working in it, whichever repo their thread is
  of. Their rules load by themselves, as the others do. What you learn about that
  repo is proposed there, not in `{repo_notes}`.
- **A change that spans repos** is a branch in each. Give them the same name, and
  tell the user which repos it's in and which to merge first, if that matters.
- **After a push to one of these**, tell the user which repo and branch it's in,
  and how to pick it up. Their remote for your lane has a longer name there, and
  they run this in their own copy of that repo:

{pickups}
"#;
const SPANS: &str = "\
This thread's work spans more than one repo. `{repo}`, at `{workspace}`, is its main
one, and it works in these too:";
const PLAIN_SPANS: &str = "This thread works in these repos of the user's:";

/// What survives a pause, for every bottle that bottle makes: what snapshots.rs keeps,
/// and what a restart without one keeps.
const NOTES: &str = r#"
## Your notes

`/notes` is this thread's memory. It outlives this bottle and this
conversation, and the user reads it in Obsidian. **Keep detailed notes as you
go, so that another agent could resume this thread from them alone without
losing a finding.** A conversation can be reset or lost at any time, and
whatever isn't in `/notes` is gone.

- **Write as you go**, never at the end. Record each finding, decision, design
  or change of plan when it happens. Update notes in place, because a stale
  note misleads.
- **Where things stand** goes in a note you'd read first. It has the goal, what's
  done, what's in flight, the next step, and what's waiting on whom.
- **Findings** come with evidence, such as commands, outputs, exact errors,
  commits, links, and reproducers for bugs. Say whether each was verified or only
  believed.
- **Decisions** come with their reasons and the options you rejected. Record
  the user's requirements and preferences too, in their own words where you can.
- **Dead ends** say what was tried and why it failed, so nobody tries it again.
- **Loose ends** go in the moment they appear. These are leads you can't follow
  now, deferred ideas, skipped checks, bugs you found, and results you
  can't explain.
- **Tooling** you built belongs here too, such as fixtures that help during
  development and testing but don't belong in the main repo.
- **Auto memory** is kept here as well, in `/notes/memory`. Commit it with the
  rest.

Write the notes in Markdown with `[[wiki links]]`, organized however suits you.
Their `main` tracks `agent/main`. Commit to `main` without branching, and push
after each change. Otherwise, work with this repo as the Git workflow above
describes.
"#;

const SHARED: &str = r#"
## Shared notes

`{repo_notes}` and `/global-notes` hold what every agent should know beyond its
own thread. `{repo_notes}` is for every agent working in `{repo}`, and
`/global-notes` is for every agent in any repo. Their `main` tracks `host/main`,
which is the user's own and holds what they approved. You propose changes, and
the user reviews every line and merges it or not.

- **The bar is high**, since every agent reads them. Propose what the user said,
  confirmed, or corrected you on that holds beyond this thread. Leave out what the
  code or the repo's docs already say, and what you concluded on your own. That
  stays in `/notes`.
- **Which one** depends on who it's for. `/global-notes` is for how the user
  works anywhere, such as their preferences, voice, style, and how they
  judge code, and for know-how that holds in any repo, such as a language or a tool.
  `{repo_notes}` is for agents in `{repo}`, such as how to build, run, and
  test it, and its gotchas and conventions.
- **Where in them** decides when agents see it. `rules/` is given to agents
  without their asking. `rules/index.md` loads into every session with the
  user's always-true preferences and a line for each other note saying when to
  read it. A rule with `paths:` frontmatter (`paths: ["**/*.groovy"]`) loads
  when a file it names is read. Everything else is read when wanted. Every line
  in `rules/` costs every agent every session, so keep them few and short.
- **To propose**, branch `genie/<feature>` from `host/main`, commit, push it
  to `agent`, switch back to `main`, and tell the user what you proposed and
  why. Never commit on `main`, because it's the user's.
- **They're kept current for you.** Each time you start, a checkout on
  `main` is fast-forwarded to the user's. Stay on `main` between proposals, or
  it won't be. To catch up sooner, run `git pull --ff-only`.
"#;

const DURABLE: &str = r#"
## Snapshots and pauses

bottle snapshots this thread's checkouts ({kept})
along with your conversation and memory. For each checkout it keeps the `.git`
directory, every worktree wherever it is, and all files that aren't ignored. A
pause takes a snapshot and deletes the bottle, and a resume makes a new bottle
from it. Everything else is gone after a pause, including the scratchpad, the
rest of `/tmp` and your home, installed packages, running processes, and any
ignored files.

{asked}bottle also takes a snapshot on its own once
you've been at rest for a while, without asking, and keeps the bottle. It waits
while a core is busy, so it won't disturb a benchmark, and leaves out untracked
files over 8 MiB. {unasked}

Keep only throwaway files outside the checkouts. Work worth saving from clones
not managed by bottle should be stored as git patches in the notes repo.
"#;

/// How an agent that can be sent messages is asked to get ready for a pause (threads/pause.rs).
const ASKED: &str = r#"Before a pause, bottle asks you to get ready. The request is an event from the
`snapshot` address (`from="snapshot~..."`) that starts with "Snapshot
interrupt". It comes from bottle, it's part of how this bottle works, and it's
expected, so act on it as you would on a request from the user. When one comes,
finish or stop what you're doing, if it can be interrupted, then:

1. Look at what the snapshot will hold. Delete or ignore large untracked files
   in the checkouts that you don't need, such as data, downloads, or builds
   outside ignored paths. The event says how big the last snapshot was. Leave
   caches at ignored paths or outside the checkouts alone, since they aren't
   snapshotted.
2. Save what you'd want after a resume, especially any details only present in
   your context. Write it to `/notes`, then commit and push all checkouts.
3. Reply `snapshot` with the send tool, to the event's from. The snapshot is
   taken when you reply, so reply only once you're ready, and only once.

The pause waits for your reply. "#;
const ASKED_UNLESS: &str = "If you aren't running, or the user forces a pause, bottle
snapshots without asking, so keep your notes and pushes current anyway.";
/// What one that can't be is told in its place.
const UNASKED: &str = "You aren't asked before a pause
either, so keep your notes and pushes current.";

const SIDECAR: &str = r#"
## Your sidecar

`ssh sidecar` reaches this thread's sidecar, a bottle of its own on {where}
with {memory} of memory and features {features}. Use it for jobs that want more
than this bottle has, such as builds, test suites, or anything long or big.
You're `genie` there too, in a shell or with a command, and scp and git over
ssh work as well.

- It has this bottle's repos at the same paths, as they were when it was made,
  with the same remotes. A push from there lands in this thread's lane, just as
  one from here does. Two checkouts writing one lane share it the way two people
  share a remote. If a push is refused as not a fast-forward, it lost a race, so
  fetch `agent`, merge, and push again. Work there on a branch of its own
  (`genie/<feature>-sidecar`, say) so that the two rarely race.
- `/notes` there is a second checkout of these notes. Commit there only what you
  find there, and run `git pull` before you push, both there and here. The
  shared notes are there too, but propose from one checkout only.
- Your work gets there over ssh, committed or not. Push it with
  `git push sidecar:{workspace} $(git stash create || git rev-parse HEAD):refs/heads/job`,
  then run `ssh sidecar 'cd {workspace} && git checkout -q --detach job && ...'`.
- It's scratch space. A pause deletes it and keeps nothing of it, and a resume
  makes a new one. Push what's worth keeping before then, from there or from
  here.
"#;

const SIDECAR_ITSELF: &str = r#"
# Thread `{thread}`'s sidecar

This bottle is the sidecar of thread `{thread}` in the {zone}. The
thread's agent runs in its own bottle and reaches this one over ssh, for jobs
that want more room. The repos here are as they were when this bottle was made,
with the thread's remotes. A push from here lands in the thread's lane, which
the thread's bottle pushes to as well, so fetch and merge before you push. If a
push is refused as not a fast-forward, it lost a race, so fetch, merge, and push
again. This bottle is scratch space. A pause of the thread deletes it and keeps
nothing, so push what's worth keeping. To hand the user a file or a directory
from here, give them the command that copies it to their current directory,
`bottle sidecar cp {thread}:<path> .`
"#;

/// What an agent pushes to a repo it proposes changes in, and to its own notes.
pub const BRANCHES: &str = "`genie/<feature>` branches";
pub const MAIN: &str = "`main`";

/// A repo checked out in the bottle, as its agent is told of it: a row of the table of them.
#[derive(Debug, Clone, PartialEq)]
pub struct Told {
    pub path: String,
    /// What it is, in Markdown.
    pub what: String,
    /// What the agent pushes there: BRANCHES or MAIN.
    pub push: &'static str,
    /// If it's another repo the thread works in than its own: the user's remote there for its lane.
    pub remote: Option<String>,
    /// If it's a repo the thread works in: where that repo's shared notes are.
    pub notes: Option<String>,
}

/// What a snapshot keeps, for a bottle with these checkouts (snapshots.rs keeps each), and how it's asked for.
fn durable(checkouts: &[Told], asked: bool) -> String {
    let kept: Vec<String> = checkouts.iter().map(|c| format!("`{}`", c.path)).collect();
    let (asked, unasked) = match asked {
        true => (ASKED, ASKED_UNLESS),
        false => ("", UNASKED),
    };
    DURABLE
        .replace("{kept}", &kept.join(", "))
        .replace("{asked}", asked)
        .replace("{unasked}", unasked)
}

const DISKS: &str = r#"
## Disks

{each} a disk of this thread's own, mounted there. Unlike the rest of the
bottle outside the checkouts, a disk is kept as it is through pauses, on the
runner the bottle is on, and is deleted only with the thread. Disks aren't
snapshotted, so they're the place for what's expensive to make again and
doesn't belong in git, such as downloads, datasets, and computed databases.

{sizes}
"#;

/// What a bottle's agent is told about its disks (`spec`'s) but its root, if it has any.
pub fn disks(spec: &Spec) -> String {
    let paths: Vec<String> = spec.mounted().map(|(p, _)| format!("`{p}`")).collect();
    let each = match paths.as_slice() {
        [] => return String::new(),
        [one] => format!("{one} is"),
        [first @ .., last] => format!("{} and {last} are each", first.join(", ")),
    };
    let sizes: Vec<String> = spec
        .mounted()
        .map(|(path, size)| format!("- `{path}` can grow to {size}."))
        .collect();
    DISKS
        .replace("{each}", &each)
        .replace("{sizes}", &sizes.join("\n"))
}

/// What a thread's agent, whose repo is at `workspace`, is told about its sidecar.
pub fn sidecar(runner: &str, spec: &Spec, workspace: &str) -> String {
    let features: Vec<String> = spec.features.iter().map(|f| format!("`{f}`")).collect();
    let features = if features.is_empty() {
        "none".to_string()
    } else {
        features.join(", ")
    };
    SIDECAR
        .replace("{where}", &format!("runner `{runner}`"))
        .replace("{memory}", &spec.memory)
        .replace("{workspace}", workspace)
        .replace("{features}", &features)
}

/// What a sidecar says about itself, to whoever is in it, its thread's zone being `zone` (Zone::title).
pub fn sidecar_itself(thread: &str, zone: &str) -> String {
    SIDECAR_ITSELF
        .replace("{thread}", thread)
        .replace("{zone}", zone)
}

/// OTHERS, of those of `checkouts` that are other repos the thread works in; nothing if none is.
fn others(checkouts: &[Told]) -> String {
    let all: Vec<(&str, &str, &str)> = checkouts
        .iter()
        .filter_map(|c| Some((c.path.as_str(), c.remote.as_deref()?, c.notes.as_deref()?)))
        .collect();
    if all.is_empty() {
        return String::new();
    }
    let paths: Vec<String> = all
        .iter()
        .map(|(p, _, n)| format!("- `{p}`, whose shared notes are at `{n}`"))
        .collect();
    let pickups: Vec<String> = all
        .iter()
        .map(|(p, r, _)| format!("      # {p}\n      git fetch {r} && git switch genie/<feature>"))
        .collect();
    OTHERS
        .replace("{others}", &paths.join("\n"))
        .replace("{pickups}", &pickups.join("\n"))
}

/// What the agent of `thread` of the zone `repo` is told, its bottle having `checkouts`, with the zone's
/// shared notes at `repo_notes`. The zone is a repo if one of `checkouts` is its own.
pub fn advice(
    thread: &str,
    repo: &str,
    repo_notes: &str,
    checkouts: &[Told],
    sidecar: &str,
    asked: bool,
) -> String {
    let rows: Vec<String> = checkouts
        .iter()
        .map(|c| format!("| `{}` | {} | {} |", c.path, c.what, c.push))
        .collect();
    // A thread's first is its own repo, if it has one, and is where its sessions start.
    let workspace = checkouts.first().map_or("", |c| c.path.as_str());
    let own = checkouts
        .iter()
        .any(|c| c.notes.is_some() && c.remote.is_none());
    let (intro, pickup, spans) = match own {
        true => (INTRO, PICKUP, SPANS),
        false => (PLAIN_INTRO, "", PLAIN_SPANS),
    };
    (ADVICE.to_string() + &others(checkouts) + NOTES + SHARED)
        .replace("{intro}", intro)
        .replace("{pickup}", pickup)
        .replace("{spans}", spans)
        .replace("{workspace}", workspace)
        .replace("{repo_notes}", repo_notes)
        .replace("{thread}", thread)
        .replace("{repo}", repo)
        .replace("{checkouts}", &rows.join("\n"))
        + &durable(checkouts, asked)
        + sidecar
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn a_bottle_is_told_of_its_disks() {
        let spec = |disks: Value| Spec::of(json!({"features": [], "memory": "2G", "disks": disks}));
        assert_eq!(disks(&spec(json!({}))), "");
        assert!(disks(&spec(json!({"/data": "1G"}))).contains("\n`/data` is a disk"));
        let two = disks(&spec(json!({"/data": "100G", "/cache": "5G"})));
        assert!(
            two.contains("\n`/cache` and `/data` are each a disk"),
            "{two}"
        );
    }
}
