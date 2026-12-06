//! What folio tells a thread's agent, appended to the bottle's own ~/BOTTLE.md.
//!
//! The bottle says what's there -- the sandbox, the checkout, the remotes. This says how to work:
//! the thread, its branches, and the exchange with the user. Often the only thing an agent is told
//! about it, so it says what the rules are for and not just what they refuse.

use crate::specs::Spec;

const ADVICE: &str = r#"
# Thread `{thread}`

This bottle tracks one thread of work, `{thread}`, in the `{repo}` repo. Each
checked out repo is an exchange with the user, and its remotes each have a role:

- `agent` is your lane. You push to it (`git push -u agent <branch>`).
- `user` is the user's lane, and only they can write to it. Their work arrives
  as `user/<branch>`.
- `host` holds the user's personal branches. A new bottle's checkouts start
  from them.

`agent` and `user` are private to this thread. Other threads can't see them.

| Repo | What it is | What you push |
| --- | --- | --- |
| `/workspace` | the work | `genie/<feature>` branches |
| `/notes` | your personal notes | `main` |
| `/repo-notes` | notes for every agent in `{repo}` | `genie/<feature>` branches |
| `/global-notes` | notes for every agent in any repo | `genie/<feature>` branches |

Files can also be shared between you and the user without git. When it helps,
ask the user to run `folio cp {thread}:<path> <destination>` or
`folio cp <path> {thread}:<destination>`.

## Git workflow

Name every branch you push `genie/<feature>`, giving each distinct line of work
its own name, and keep pushing to it as the work goes on. This thread's first is
`genie/{thread}`. You may force-push and delete branches on `agent`: folio keeps
what each force-push or delete replaced, for the user to see and delete. When a
branch is done with, superseded or abandoned, delete it from `agent`
(`git push agent --delete <branch>`) and say so. If a push is refused as not a
fast-forward, the lane moved since you fetched it. Fetch `agent`, merge, and
push again, rather than forcing over what you haven't seen. After a push to
`/workspace`, tell the user the branch and how to pick it up:

    git fetch bottle/{thread} && git switch genie/<feature>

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

/// What survives a pause, for every bottle folio makes (the broker's too): what snapshots.rs keeps,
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

`/repo-notes` and `/global-notes` hold what every agent should know beyond its
own thread. `/repo-notes` is for every agent working in `{repo}`, and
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
  `/repo-notes` is for agents in `{repo}`, such as how to build, run, and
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
- **They're kept current for you.** Each time Claude starts, a checkout on
  `main` is fast-forwarded to the user's. Stay on `main` between proposals, or
  it won't be. To catch up sooner, run `git pull --ff-only`.
"#;

const DURABLE: &str = r#"
## Snapshots and pauses

folio snapshots this thread's checkouts ({kept})
along with your conversation and memory. For each checkout it keeps the `.git`
directory, every worktree wherever it is, and all files that aren't ignored. A
pause takes a snapshot and deletes the bottle, and a resume makes a new bottle
from it. Everything else is gone after a pause, including the scratchpad, the
rest of `/tmp` and your home, installed packages, running processes, and any
ignored files.

Before a snapshot, folio asks you to get ready. The request is an event from the
`snapshot` address (`from="snapshot~..."`) that starts with "Snapshot
interrupt". It comes from folio, it's part of how this bottle works, and it's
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

If the user is pausing, the pause waits for your reply. folio also takes a
snapshot on its own once you've been at rest for a while ("Automated snapshot
interrupt"), and keeps the bottle. If you're running background work that a
snapshot would disturb, ignore that request, and it will be asked again later.
If Claude isn't running, or the user forces it, folio snapshots without asking,
so keep your notes and pushes current anyway.

Keep only throwaway files outside the checkouts. Work worth saving from clones
not managed by bottle should be stored as git patches in the notes repo.
"#;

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
  `git push sidecar:/workspace $(git stash create || git rev-parse HEAD):refs/heads/job`,
  then run `ssh sidecar 'cd /workspace && git checkout -q --detach job && ...'`.
- It's scratch space. A pause deletes it and keeps nothing of it, and a resume
  makes a new one. Push what's worth keeping before then, from there or from
  here.
"#;

const SIDECAR_ITSELF: &str = r#"
# Thread `{thread}`'s sidecar

This bottle is the sidecar of thread `{thread}` in the `{repo}` repo. The
thread's agent runs in its own bottle and reaches this one over ssh, for jobs
that want more room. The repos here are as they were when this bottle was made,
with the thread's remotes. A push from here lands in the thread's lane, which
the thread's bottle pushes to as well, so fetch and merge before you push. If a
push is refused as not a fast-forward, it lost a race, so fetch, merge, and push
again. This bottle is scratch space. A pause of the thread deletes it and keeps
nothing, so push what's worth keeping. To hand the user a file or a directory
from here, give them the command that copies it to their current directory,
`folio sidecar cp {thread}:<path> .`
"#;

/// What a snapshot keeps, for a bottle with these mounts (snapshots.rs keeps each), and how it's asked for.
pub fn durable(paths: &[&str]) -> String {
    let kept: Vec<String> = paths.iter().map(|p| format!("`{p}`")).collect();
    DURABLE.replace("{kept}", &kept.join(", "))
}

/// What a thread's agent is told about its sidecar.
pub fn sidecar(runner: &str, spec: &Spec) -> String {
    let features: Vec<String> = spec.features.iter().map(|f| format!("`{f}`")).collect();
    let features = if features.is_empty() {
        "none".to_string()
    } else {
        features.join(", ")
    };
    SIDECAR
        .replace("{where}", &format!("runner `{runner}`"))
        .replace("{memory}", &spec.memory)
        .replace("{features}", &features)
}

/// What a sidecar says about itself, to whoever is in it.
pub fn sidecar_itself(thread: &str, repo: &str) -> String {
    SIDECAR_ITSELF
        .replace("{thread}", thread)
        .replace("{repo}", repo)
}

pub fn advice(thread: &str, repo: &str, paths: &[&str], sidecar: &str) -> String {
    (ADVICE.to_string() + NOTES + SHARED)
        .replace("{thread}", thread)
        .replace("{repo}", repo)
        + &durable(paths)
        + sidecar
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// As folio says it, word for word: tests/fixtures/advice*.txt are what an agent is told,
    /// kept as files, so a change to the wording shows in review.
    #[test]
    fn as_it_was() {
        let spec = Spec::of(json!({"features": ["tools", "jvm:version=21"], "memory": "8G"}));
        assert_eq!(
            advice(
                "fix-it",
                "project",
                &["/workspace", "/notes", "/repo-notes", "/global-notes"],
                &sidecar("box", &spec)
            ),
            include_str!("../tests/fixtures/advice.txt")
        );
        let spec = Spec::of(json!({"features": [], "memory": "2G"}));
        assert_eq!(
            sidecar_itself("fix-it", "project") + &durable(&["/notes"]) + &sidecar("box", &spec),
            include_str!("../tests/fixtures/advice-sidecar.txt")
        );
    }
}
