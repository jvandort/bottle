//! `bottle hook`: the git hooks bottle has git run: for a push from a bottle to its hub (bottle
//! serve's git service), and for a thread's lane remote in the repo (lanes.rs).
//!
//! The hub's, for a push from a bottle: `git receive-pack`, which bottle serve runs for the push
//! (serve/git.rs), runs them on this machine, never in the bottle, with core.hooksPath at scripts
//! bottle serve writes in bottle's home that run this program's `hook` (hooks_dir). The repo's
//! own hooks never run.
//!
//!     bottle-cli hook pre-receive|post-receive
//!
//! pre-receive is bottle's rules for a push. It has a namespace: what confines a push is
//! GIT_NAMESPACE, not this hook, since receive-pack reads and writes only refs/namespaces/<it>/, so
//! the hub's own refs are neither advertised to the bottle nor reachable by it. A push without one
//! would write the hub's own refs, so it's refused, whole. And a rewrite leaves nothing of the
//! user's behind: a branch whose copy in the user's lane has commits the bottle never merged, in
//! what it was or what it's pushing, can't be rewritten, and the push is refused, whole. A
//! fast-forward or a delete can, which leave the user's lane as it was. Where the bottle had
//! taken all of the user's copy, post-receive deletes it (retire_users), so the user's next push
//! isn't refused as behind.
//!
//! post-receive brings the hub's checked-out branches up to what the bottle pushed, once the push's
//! refs have moved. Its stdin is receive-pack's `<old> <new> <ref>` lines, the refs as the bottle
//! named them, inside its namespace. What it says on stdout reaches the bottle as `remote:` lines in
//! its push's output, and goes to $BOTTLE_GIT_HOOK_LOG for bottle serve's log.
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
//! don't run, as for
//! the push itself, but for the fetch, which is what you'd run yourself.
//!
//! The bottle never learns host paths from this: a worktree is named by its directory's name, and
//! only when it isn't the main one.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::sync::OnceLock;

const USAGE: &str = "hook pre-receive|post-receive|lane-pre-receive";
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

/// The hooks bottle serve has receive-pack run: in bottle's home, scripts that run this program,
/// written once a process (this program may have moved since the last one).
pub fn hooks_dir() -> io::Result<PathBuf> {
    static WRITTEN: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    WRITTEN
        .get_or_init(|| {
            write(
                &crate::home().join("hooks"),
                &[
                    ("pre-receive", "pre-receive"),
                    ("post-receive", "post-receive"),
                ],
            )
            .map_err(|e| e.to_string())
        })
        .clone()
        .map_err(io::Error::other)
}

/// Git's `hooks` in `dir`, each (the hook, this program's `hook` command it is) a script that runs
/// this program as that command.
pub fn write(dir: &Path, hooks: &[(&str, &str)]) -> io::Result<PathBuf> {
    let me = crate::bottle_vm::me();
    fs::create_dir_all(dir)?;
    for (hook, command) in hooks {
        let script = format!(
            "#!/bin/sh\n# bottle's (serve/hook.rs).\nexec '{}' hook {command}\n",
            me.replace('\'', r"'\''")
        );
        // Whole or not at all: a push may be running the one there.
        let partial = dir.join(format!(".{hook}.{}", std::process::id()));
        fs::write(&partial, script)?;
        fs::set_permissions(&partial, fs::Permissions::from_mode(0o755))?;
        fs::rename(&partial, dir.join(hook))?;
    }
    Ok(dir.to_path_buf())
}

pub fn main(mut args: impl Iterator<Item = String>) -> ExitCode {
    match (args.next().as_deref(), args.next()) {
        (Some("pre-receive"), None) => pre_receive(),
        (Some("post-receive"), None) => post_receive(),
        (Some("lane-pre-receive"), None) => lane_pre_receive(),
        _ => crate::usage_error(USAGE),
    }
}

/// A push to a thread's lane remote (lanes.rs): a branch it deletes from the user's lane is
/// deleted from the agent's too, if it's still what the user last fetched of it, in one
/// compare-and-delete, so a push from the agent since keeps it, and the push is refused, saying so.
/// Its versions go with it.
/// The -c settings the remote's receive-pack runs with say which remote and lane: bottle.remote and
/// bottle.out.
fn lane_pre_receive() -> ExitCode {
    // The rest is the repo's own refs, outside the namespace; and a delete needs no objects, so
    // none of the quarantine a push with new ones gets.
    let git = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .args(args)
            .env_remove("GIT_NAMESPACE")
            .env_remove("GIT_QUARANTINE_PATH")
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let (Some(remote), Some(out)) = (
        git(&["config", "bottle.remote"]),
        git(&["config", "bottle.out"]),
    ) else {
        return ExitCode::FAILURE;
    };
    let mut kept = false;
    for line in io::stdin().lines().map_while(Result::ok) {
        let mut words = line.split_whitespace();
        let (Some(_old), Some(new), Some(name)) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        if new.chars().any(|c| c != '0') {
            continue;
        }
        let branch = name.strip_prefix("refs/heads/").unwrap_or(name);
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
        if fetched.as_deref() == Some(agent.as_str())
            && git(&["update-ref", "-d", &lane, &agent]).is_some()
        {
            // Its versions too: it's done with.
            let prefix = crate::lanes::versions_prefix(&out, branch);
            for version in git(&["for-each-ref", "--format=%(refname)", &prefix])
                .unwrap_or_default()
                .lines()
            {
                git(&["update-ref", "-d", version]);
            }
            println!("bottle: deleted {branch} from the agent's lane");
        } else {
            println!("bottle: kept {branch}: the agent has pushed to it since you fetched it");
            kept = true;
        }
    }
    if kept {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn pre_receive() -> ExitCode {
    if std::env::var("GIT_NAMESPACE")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("bottle: this push has no namespace; refusing it");
        return ExitCode::FAILURE;
    }
    let namespace = std::env::var("GIT_NAMESPACE").unwrap_or_default();
    let Some(users) = users_namespace(&namespace) else {
        return ExitCode::SUCCESS;
    };
    let mut refused = false;
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [old, new, reference] = fields[..] else {
            continue;
        };
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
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
            eprintln!(
                "bottle: refusing to rewrite {branch}: the user's {branch} has commits you never \
                 merged, which this would leave behind. Fetch `user`, merge, and push again."
            );
            refused = true;
        }
    }
    if refused {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The user's lane beside the bottle's lane `namespace` (`<thread>-out`), if it is one.
fn users_namespace(namespace: &str) -> Option<String> {
    let thread = namespace.strip_suffix(&format!("-{}", crate::lanes::OUT))?;
    Some(crate::lanes::namespace(thread, crate::lanes::IN))
}

/// git in the hub, as pre-receive has it: the push's objects in quarantine readable, its namespace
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

fn post_receive() -> ExitCode {
    let git_dir = std::env::var_os("GIT_DIR").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let git_dir = fs::canonicalize(&git_dir).unwrap_or(git_dir);
    let namespace = std::env::var("GIT_NAMESPACE").unwrap_or_default();
    // Each branch pushed: where it was, and where it is now (ZERO if deleted).
    let mut moved = BTreeMap::new();
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if let [old, new, reference] = fields[..]
            && let Some(branch) = reference.strip_prefix("refs/heads/")
        {
            moved.insert(branch.to_string(), (old.to_string(), new.to_string()));
        }
    }
    if moved.is_empty() || namespace.is_empty() {
        return ExitCode::SUCCESS;
    }
    let mut said = keep_versions(&git_dir, &namespace, &moved);
    said.extend(retire_users(&git_dir, &namespace, &moved));
    said.extend(follow_push(&git_dir, &namespace, &moved));
    said.retain(|s| !s.is_empty());
    for line in &said {
        println!("bottle: {line}");
    }
    if let Some(log) = std::env::var_os("BOTTLE_GIT_HOOK_LOG")
        && !said.is_empty()
        && let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(log)
    {
        let _ = file.write_all(
            said.iter()
                .map(|s| format!("{s}\n"))
                .collect::<String>()
                .as_bytes(),
        );
    }
    ExitCode::SUCCESS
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
    let Ok(lock) = fs::File::create(git_dir.join("bottle-follow.lock")) else {
        return vec![];
    };
    // Released at return, as `lock` closes.
    let _ = lock.lock();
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
