//! What a push does, beyond moving the refs pushed: the rules of a push from a bottle to its hub, the
//! repo its thread is of (refusals, received), and of one from the user to a thread's lane remote
//! (delete_from_lane, for lanes.rs). hook.rs is what git runs, which asks these.
//!
//! A bottle's push is `git receive-pack`'s, which bottle serve runs for it (serve/git), on this machine,
//! never in the bottle, with bottle's hooks (git_hooks.rs). The repo's own hooks never run.
//!
//! Before it's taken (refusals), it must have a namespace: what confines a push is
//! GIT_NAMESPACE, not this rule, since receive-pack reads and writes only refs/namespaces/<it>/, so
//! the hub's own refs are neither advertised to the bottle nor reachable by it. A push without one
//! would write the hub's own refs, so it's refused, whole. And a rewrite leaves nothing of the
//! user's behind: a branch whose copy in the user's lane has commits the bottle never merged, in
//! what it was or what it's pushing, can't be rewritten, and the push is refused, whole. A
//! fast-forward or a delete can, which leave the user's lane as it was. Where the bottle had
//! taken all of the user's copy, it's deleted after (retire_users), so the user's next push
//! isn't refused as behind.
//!
//! After (received), the hub's checked-out branches are brought up to what the bottle pushed, once the
//! push's refs have moved.
//!
//! A branch of the hub's follows a push when its upstream is a remote reading the push's namespace
//! -- bottle's `bottle/<thread>`, whose uploadpack is `git --namespace=<thread>-out upload-pack` --
//! and the bottle pushed the branch of that name. That remote is fetched first, so its tracking
//! refs are current too. On unless the repo says `git config bottle.follow false`.
//!
//! Following is `git merge --ff-only`, or, for a rewrite of what the hub's branch was at,
//! `git reset --keep`, in whichever worktree has the branch checked out, and nothing else: a
//! branch with commits of the hub's own, a change in the way, or a worktree in the middle of a
//! merge, rebase, cherry-pick, revert or bisect is left as it is, and the bottle is told why. The
//! working line of the curate review a worktree is reading stands in for a branch checked out
//! there (curate's read mode has its clean line checked out): `curate status --porcelain` says
//! which it is, and the same git runs through `curate git`, so what arrived shows as unread. A
//! branch checked out nowhere is moved without files, a paused review's working line too: if a
//! rewrite took the review's base away, curate asks for one when it's next read. The repo's hooks
//! don't run, as for the push itself, but for the fetch, which is what you'd run yourself.
//!
//! The bottle never learns host paths from this: a worktree is named by its directory's name, and
//! only when it isn't the main one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::lock::Lock;

const ZERO: &str = "0000000000000000000000000000000000000000";
/// What a worktree may be in the middle of, by the file under its git dir that says so.
const IN_PROGRESS: [(&str, &str); 7] = [
    ("MERGE_HEAD", "a merge"),
    ("CHERRY_PICK_HEAD", "a cherry-pick"),
    ("REVERT_HEAD", "a revert"),
    ("BISECT_LOG", "a bisect"),
    ("rebase-merge", "a rebase"),
    ("rebase-apply", "a rebase"),
    ("index.lock", "another git command"),
];

/// A ref a push updates, as git tells its hooks: from `old` to `new`, ZERO for none. The ref is as the
/// pusher named it, inside its namespace.
pub struct Update {
    pub old: String,
    pub new: String,
    pub reference: String,
}

impl Update {
    /// One of git's lines, `<old> <new> <ref>`.
    pub fn parse(line: &str) -> Option<Update> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [old, new, reference] = fields[..] else {
            return None;
        };
        Some(Update {
            old: old.into(),
            new: new.into(),
            reference: reference.into(),
        })
    }

    /// The branch it is, if it's one.
    fn branch(&self) -> Option<&str> {
        self.reference.strip_prefix("refs/heads/")
    }
}

/// What the user's push `updates` to a thread's lane remote `remote` deletes, deleted from the agent's
/// lane `out` too: a branch that's still what the user last fetched of it, in one compare-and-delete,
/// so a push from the agent since keeps it. Its versions go with it. What was said of each: Err for
/// one kept, which the push is refused for. Run in the repo.
pub fn delete_from_lane(
    remote: &str,
    out: &str,
    updates: &[Update],
) -> Vec<Result<String, String>> {
    // The repo's own refs, outside the namespace; and a delete needs no objects, so none of the
    // quarantine a push with new ones gets.
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .args(args)
            .env_remove("GIT_NAMESPACE")
            .env_remove("GIT_QUARANTINE_PATH")
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| stdout(&out))
    };
    let mut said = Vec::new();
    // As many zeros as the repo's ids have digits.
    let deletes = |u: &&Update| u.new.chars().all(|c| c == '0');
    for update in updates.iter().filter(deletes) {
        let name = &update.reference;
        let branch = update.branch().unwrap_or(name);
        let lane = format!("refs/namespaces/{out}/{name}");
        let Some(agent) = git(&["rev-parse", "-q", "--verify", &lane]) else {
            continue;
        };
        let fetched = git(&[
            "rev-parse",
            "-q",
            "--verify",
            &format!("refs/remotes/{remote}/{branch}"),
        ]);
        if fetched.as_deref() != Some(agent.as_str())
            || git(&["update-ref", "-d", &lane, &agent]).is_none()
        {
            said.push(Err(format!(
                "kept {branch}: the agent has pushed to it since you fetched it"
            )));
            continue;
        }
        // Its versions too: it's done with.
        let prefix = crate::lanes::versions_prefix(out, branch);
        for version in git(&["for-each-ref", "--format=%(refname)", &prefix])
            .unwrap_or_default()
            .lines()
        {
            git(&["update-ref", "-d", version]);
        }
        said.push(Ok(format!("deleted {branch} from the agent's lane")));
    }
    said
}

/// Why a bottle's push of `updates` into `namespace` is refused, if it is: one without a namespace,
/// or a rewrite that leaves behind what the user handed over. Run as receive-pack runs its
/// pre-receive, in the hub, with the push's objects in quarantine.
pub fn refusals(namespace: &str, updates: &[Update]) -> Vec<String> {
    if namespace.is_empty() {
        return vec!["this push has no namespace; refusing it".into()];
    }
    let Some(users) = users_namespace(namespace) else {
        return vec![];
    };
    let mut refused = Vec::new();
    for update in updates {
        let Update {
            old,
            new,
            reference,
        } = update;
        let Some(branch) = update.branch() else {
            continue;
        };
        // A fast-forward or a delete leaves the user's lane as it was.
        if old == ZERO
            || new == ZERO
            || quarantined(&["merge-base", "--is-ancestor", old, new]).is_some()
        {
            continue;
        }
        let theirs = format!("refs/namespaces/{users}/{reference}");
        let Some(theirs) = quarantined(&["rev-parse", "-q", "--verify", &theirs]) else {
            continue;
        };
        let has = |tip: &str| quarantined(&["merge-base", "--is-ancestor", &theirs, tip]).is_some();
        // A rewrite that leaves behind what the user handed over, never taken.
        if !has(new) && !has(old) {
            refused.push(format!(
                "refusing to rewrite {branch}: the user's {branch} has commits you never \
                 merged, which this would leave behind. Fetch `user`, merge, and push again."
            ));
        }
    }
    refused
}

/// What follows a bottle's push of `updates` into `namespace` of the hub at `git_dir`, once its refs
/// have moved: versions kept, the user's lane's copies retired, and the hub's branches brought up to
/// it. What was said of each, for the bottle.
pub fn received(git_dir: &Path, namespace: &str, updates: &[Update]) -> Vec<String> {
    // Each branch pushed: where it was, and where it is now (ZERO if deleted).
    let moved: BTreeMap<String, (String, String)> = updates
        .iter()
        .filter_map(|u| Some((u.branch()?.to_string(), (u.old.clone(), u.new.clone()))))
        .collect();
    if moved.is_empty() || namespace.is_empty() {
        return vec![];
    }
    let mut said = keep_versions(git_dir, namespace, &moved);
    said.extend(retire_users(git_dir, namespace, &moved));
    said.extend(follow_push(git_dir, namespace, &moved));
    said.retain(|s| !s.is_empty());
    said
}

/// The user's lane beside the bottle's lane `namespace` (`<thread>-out`), if it is one.
fn users_namespace(namespace: &str) -> Option<String> {
    let thread = namespace.strip_suffix(&format!("-{}", crate::lanes::OUT))?;
    Some(crate::lanes::namespace(thread, crate::lanes::IN))
}

/// git in the hub, before a push is taken: the push's objects in quarantine readable, its namespace
/// not applied. Its stdout, trimmed, if it succeeded.
fn quarantined(args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .env_remove("GIT_NAMESPACE")
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| stdout(&out))
}

/// The user's lane's copy of each branch the push rewrote, where the branch had all of it before:
/// handed over and taken, then rewritten on purpose. Deleted, so the user's next push to it isn't
/// refused as behind, and nothing's lost: the branch's version (keep_versions) holds it. What was
/// said of each, for the bottle.
fn retire_users(
    git_dir: &Path,
    namespace: &str,
    moved: &BTreeMap<String, (String, String)>,
) -> Vec<String> {
    let Some(users) = users_namespace(namespace) else {
        return vec![];
    };
    let has = |a: &str, b: &str| {
        git(git_dir, false, &["merge-base", "--is-ancestor", a, b])
            .status
            .success()
    };
    let mut said = Vec::new();
    for (branch, (old, new)) in moved {
        if old == ZERO || new == ZERO || has(old, new) {
            continue;
        }
        let reference = format!("refs/namespaces/{users}/refs/heads/{branch}");
        let theirs = stdout(&git(
            git_dir,
            false,
            &["rev-parse", "-q", "--verify", &reference],
        ));
        if theirs.is_empty() || has(&theirs, new) || !has(&theirs, old) {
            continue;
        }
        if git(git_dir, false, &["update-ref", "-d", &reference, &theirs])
            .status
            .success()
        {
            said.push(format!(
                "deleted the user's lane's {branch}: you'd taken all of it, and rewrote it"
            ));
        }
    }
    said
}

/// The hub's own git: none of receive-pack's environment (its namespace, its git dir, bottle's
/// config for the push), and, but for `hooks`, none of the repo's hooks.
fn git(cwd: &Path, hooks: bool, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    if !hooks {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap_or_else(|e| Output {
            status: std::os::unix::process::ExitStatusExt::from_raw(127 << 8),
            stdout: vec![],
            stderr: format!("git: {e}").into_bytes(),
        })
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Every branch the push rewrote or deleted keeps what it was, as its next version (lanes.rs):
/// what was pushed is never lost, nor history made up without a record of what it replaced. One
/// a version for each push, however many commits it rewrote. What was said of each, for the bottle.
fn keep_versions(
    git_dir: &Path,
    namespace: &str,
    moved: &BTreeMap<String, (String, String)>,
) -> Vec<String> {
    let mut said = Vec::new();
    for (branch, (old, new)) in moved {
        let kept = old != ZERO
            && (new == ZERO
                || !git(git_dir, false, &["merge-base", "--is-ancestor", old, new])
                    .status
                    .success());
        if !kept {
            continue;
        }
        let prefix = crate::lanes::versions_prefix(namespace, branch);
        let listed = git(
            git_dir,
            false,
            &["for-each-ref", "--format=%(refname)", &prefix],
        );
        let n = stdout(&listed)
            .lines()
            .filter_map(|r| r.strip_prefix(&prefix)?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let version = format!("{prefix}{n}");
        // Made, never moved: a version is what was.
        let made = git(git_dir, false, &["update-ref", &version, old, ZERO]);
        said.push(if made.status.success() {
            let what = if new == ZERO { "deleted" } else { "rewrote" };
            format!("you {what} {branch}: what it was is kept, as its version {n}")
        } else {
            format!(
                "couldn't keep what {branch} was as a version: {}",
                String::from_utf8_lossy(&made.stderr).trim()
            )
        });
    }
    said
}

/// The hub's branches brought up to `pushed`, the branches the bottle pushed into `namespace`:
/// what happened, a line each, for the bottle.
fn follow_push(
    git_dir: &Path,
    namespace: &str,
    moved: &BTreeMap<String, (String, String)>,
) -> Vec<String> {
    // One push at a time moves a repo's branches, whichever bottle it's from.
    // Released at return, as it's dropped.
    let Ok(_held) = Lock::at(git_dir.join("bottle-follow.lock")).wait("following a push") else {
        return vec![];
    };
    let main_worktree = (git_dir.file_name().is_some_and(|n| n == ".git"))
        .then(|| git_dir.parent().unwrap().to_path_buf());
    let mut said = Vec::new();
    // Your branch, and where the bottle's it tracks was, and is now.
    let mut targets: BTreeMap<String, (String, String)> = BTreeMap::new();
    if stdout(&git(git_dir, false, &["config", "--bool", "bottle.follow"])) != "false" {
        let readers = readers(git_dir, namespace);
        for remote in &readers {
            // With the repo's own hooks, from its working tree, as `git fetch` would be run there.
            let fetched = git(
                main_worktree.as_deref().unwrap_or(git_dir),
                true,
                &["fetch", "--quiet", "--prune", remote],
            );
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&fetched.stderr),
                String::from_utf8_lossy(&fetched.stdout)
            );
            said.extend(
                text.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(String::from),
            );
        }
        let upstreams = git(
            git_dir,
            false,
            &[
                "for-each-ref",
                "--format=%(refname:short)\t%(upstream)",
                "refs/heads",
            ],
        );
        for line in stdout(&upstreams).lines() {
            let (local, upstream) = line.split_once('\t').unwrap_or((line, ""));
            for remote in &readers {
                if let Some(branch) = upstream.strip_prefix(&format!("refs/remotes/{remote}/"))
                    && let Some((old, new)) = moved.get(branch)
                    && new != ZERO
                {
                    targets
                        .entry(local.to_string())
                        .or_insert_with(|| (old.clone(), new.clone()));
                }
            }
        }
    }
    let checked_out = worktrees(git_dir);
    // curate's, if it reviews here: the working line of the review a worktree is reading, which
    // stands in for the branch there.
    let curating = !targets.is_empty() && git_dir.join("curate").is_dir();
    let reading = match curating {
        true => reading(checked_out.values()),
        false => BTreeMap::new(),
    };
    let label = |at: &PathBuf| {
        if Some(at) == main_worktree.as_ref() {
            String::new()
        } else {
            let name = at
                .file_name()
                .map_or(String::new(), |n| n.to_string_lossy().into_owned());
            format!(" (in worktree {name})")
        }
    };
    for (branch, (old, commit)) in &targets {
        if let Some(at) = checked_out.get(branch) {
            said.push(follow(branch, old, commit, at, &label(at), false));
        } else if let Some(at) = reading.get(branch) {
            let label = format!("{} (in their curate review)", label(at));
            said.push(follow(branch, old, commit, at, &label, true));
        } else {
            said.push(move_branch(git_dir, branch, old, commit));
        }
    }
    said
}

/// The hub's remotes that read `namespace`: their uploadpack runs upload-pack in it.
fn readers(git_dir: &Path, namespace: &str) -> Vec<String> {
    let out = git(
        git_dir,
        false,
        &["config", "--get-regexp", r"^remote\..*\.uploadpack$"],
    );
    let flag = format!("--namespace={namespace}");
    stdout(&out)
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            let reads = value.match_indices(&flag).any(|(at, _)| {
                value[at + flag.len()..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
            });
            let name = key.strip_prefix("remote.")?.strip_suffix(".uploadpack")?;
            reads.then(|| name.to_string())
        })
        .collect()
}

/// Each checked-out branch's worktree, by branch name.
fn worktrees(git_dir: &Path) -> BTreeMap<String, PathBuf> {
    let out = git(git_dir, false, &["worktree", "list", "--porcelain"]);
    let mut result = BTreeMap::new();
    let mut path = None;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let (Some(branch), Some(p)) = (line.strip_prefix("branch refs/heads/"), &path) {
            result.insert(branch.to_string(), p.clone());
        }
    }
    result
}

/// Your branch `branch`, checked out nowhere, moved to `commit`, the bottle's it tracks having been
/// at `old`: a fast-forward, or a rewrite of what you hadn't added to. A paused curate review's
/// working line moves too: a rewrite past its base is curate's to ask about when it's next read.
/// What happened, for the bottle.
fn move_branch(git_dir: &Path, branch: &str, old: &str, commit: &str) -> String {
    let local = format!("refs/heads/{branch}");
    let tip = stdout(&git(
        git_dir,
        false,
        &["rev-parse", "--verify", "--quiet", &local],
    ));
    if tip == commit || tip.is_empty() {
        return String::new();
    }
    let ahead = git(
        git_dir,
        false,
        &["merge-base", "--is-ancestor", &tip, commit],
    )
    .status
    .success();
    if !ahead && tip != old {
        return format!("didn't move the user's {branch}: it has commits yours doesn't");
    }
    let moved = git(git_dir, false, &["update-ref", &local, commit, &tip]);
    if !moved.status.success() {
        return format!(
            "didn't move the user's {branch}: {}",
            String::from_utf8_lossy(&moved.stderr).trim()
        );
    }
    format!(
        "moved the user's {branch} to {}{}",
        &commit[..12.min(commit.len())],
        if ahead { "" } else { ", rewritten" }
    )
}

/// The working lines of the curate reviews being read in `worktrees`, by branch name, with the
/// worktree: `curate status --porcelain` in each.
fn reading<'a>(worktrees: impl Iterator<Item = &'a PathBuf>) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    for at in worktrees {
        let said = stdout(&curate(at, &["status", "--porcelain"]));
        let field = |key: &str| {
            said.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .map(String::from)
        };
        if field("mode").as_deref() == Some("read")
            && let Some(working) = field("working")
            && let Some(branch) = working.strip_prefix("refs/heads/")
        {
            found.insert(branch.to_string(), at.clone());
        }
    }
    found
}

/// curate, as bottle finds it (review.rs), run in `cwd` with none of receive-pack's environment.
fn curate(cwd: &Path, args: &[&str]) -> Output {
    let program = crate::review::curate();
    let mut command = Command::new(&program);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap_or_else(|e| Output {
            status: std::os::unix::process::ExitStatusExt::from_raw(127 << 8),
            stdout: vec![],
            stderr: format!("{program}: {e}").into_bytes(),
        })
}

/// What git operation the worktree at `at` is in the middle of, if any.
fn busy(at: &Path) -> Option<&'static str> {
    IN_PROGRESS.iter().find_map(|(name, what)| {
        let path = stdout(&git(at, false, &["rev-parse", "--git-path", name]));
        (!path.is_empty() && at.join(path).exists()).then_some(*what)
    })
}

/// `branch`, checked out at `at`, brought to `commit`, the bottle's branch it tracks having been
/// at `old`: fast-forwarded, or, if the bottle rewrote it and yours was where it was, moved to
/// the rewrite (`reset --keep`, so a change of yours stays, or it doesn't move), what it was
/// being kept as a version. What happened, for the bottle.
///
/// With `review`, `branch` is the working line of the curate review being read at `at`, which
/// isn't checked out there: its clean line is. The same git runs in curate's write mode, for as
/// long as it takes, through `curate git`, so what arrived shows in the review as unread.
fn follow(branch: &str, old: &str, commit: &str, at: &Path, label: &str, review: bool) -> String {
    let tip = match review {
        true => format!("refs/heads/{branch}"),
        false => "HEAD".into(),
    };
    let head = stdout(&git(at, false, &["rev-parse", "--verify", "--quiet", &tip]));
    if head == commit {
        return String::new();
    }
    let ahead = git(at, false, &["merge-base", "--is-ancestor", &head, commit])
        .status
        .success();
    let rewritten = !ahead && head == old;
    if !ahead && !rewritten {
        return format!("didn't move the user's {branch}{label}: it has commits yours doesn't");
    }
    if let Some(doing) = busy(at) {
        return format!("didn't move the user's {branch}{label}: it's in the middle of {doing}");
    }
    let args: &[&str] = match rewritten {
        true => &["reset", "--keep", "--quiet", commit],
        false => &["merge", "--ff-only", "--quiet", commit],
    };
    let merged = match review {
        true => curate(at, &[&["git"][..], args].concat()),
        false => git(at, false, args),
    };
    if !merged.status.success() {
        let said = if merged.stderr.is_empty() {
            &merged.stdout
        } else {
            &merged.stderr
        };
        let said = String::from_utf8_lossy(said);
        let lines: Vec<&str> = said.lines().collect();
        let mut why = lines
            .iter()
            .map(|l| l.trim())
            .find(|l| !l.is_empty())
            .map(|l| l.strip_prefix("error: ").unwrap_or(l).to_string())
            .unwrap_or_else(|| format!("exit {}", merged.status.code().unwrap_or(-1)));
        // git lists what's in the way, indented.
        let files: Vec<&str> = lines
            .iter()
            .filter(|l| l.starts_with('\t'))
            .map(|l| l.trim())
            .collect();
        if !files.is_empty() {
            why.push(' ');
            why.push_str(&files[..files.len().min(5)].join(", "));
            if files.len() > 5 {
                why.push_str(&format!(" and {} more", files.len() - 5));
            }
        }
        return format!("didn't move the user's {branch}{label}: {why}");
    }
    format!(
        "moved the user's {branch}{label} to {}{}, files and all",
        &commit[..12.min(commit.len())],
        if rewritten { ", rewritten" } else { "" }
    )
}
