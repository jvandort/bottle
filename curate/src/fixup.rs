//! Folding approved changes into a clean commit that already exists.
//!
//! All of it happens in the object database: no checkout, no stash, no temporary worktree. The
//! clean branch moves once, by a single update-ref, after every step has succeeded.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::args::Args;
use crate::error::{Refused, Result};
use crate::gitcmd::{Conflicts, commit_tree, merge_tree, metadata, parents_of};
use crate::state::{Mode, Repo, Session, abbrev, named, read, short, write};
use crate::timing;

/// A fixup paused on a conflict, as it sits on disk.
struct FixupState {
    /// The commit being folded into.
    target: String,
    /// The rebuilt clean tip so far, "" at the fold.
    done: String,
    /// "fold" or "replay".
    stage: String,
    /// The commit being replayed, "" at the fold.
    current: String,
    /// merge-tree's tree, with markers in it.
    conflicted_tree: String,
    /// Commits still to replay, oldest first.
    todo: Vec<String>,
}

fn fixup_state(session: &Session) -> FixupState {
    let d = session.fixup_dir();
    FixupState {
        target: read(&d.join("target")),
        done: read(&d.join("done")),
        stage: read(&d.join("stage")),
        current: read(&d.join("current")),
        conflicted_tree: read(&d.join("conflicted_tree")),
        todo: read(&d.join("todo"))
            .lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
    }
}

// -- resolving
//
// A conflict is resolved in files under `<fixup>/stages/`, not in your working tree, which is the
// whole reason you can keep writing code while one is paused. `materialise` puts them there,
// `scan` reads back what you did to them, and both `resolve` and `fixup --continue` go through
// the pair. So editing them by hand works exactly as well as a merge tool does, which matters
// because a merge tool isn't always configured.

const SIDES: [(u32, &str); 3] = [(1, "BASE"), (2, "LOCAL"), (3, "REMOTE")];

/// Whether a file still has conflict markers in it.
///
/// The same test a person applies. There's no index here with unmerged entries to ask instead,
/// since none of this touches one. A resolution that deliberately keeps a line beginning
/// `<<<<<<< ` is rare enough to be worth the false alarm, which `--continue` names the file for.
fn conflicted(data: &[u8]) -> bool {
    let starts = |marker: &[u8]| {
        data.split(|b| *b == b'\n')
            .any(|line| line.starts_with(marker))
    };
    starts(b"<<<<<<< ") && starts(b">>>>>>> ")
}

fn stage_path(stages: &Path, path: &str, label: Option<&str>) -> PathBuf {
    let scratch = stages.join(path);
    match label {
        None => scratch,
        Some(label) => {
            let mut name = scratch.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".{label}"));
            scratch.with_file_name(name)
        }
    }
}

/// Write the three sides and the marked-up file, once.
///
/// Once, because these files are where a resolution lives. A second `resolve` mustn't overwrite
/// what you edited by hand the first time. All of it is bytes, since content is content, and a
/// decode here would corrupt it.
fn materialise(repo: &Repo, session: &Session, conflicts: &Conflicts) -> Result<PathBuf> {
    let stages = session.fixup_dir().join("stages");
    if session.fixup_dir().join("materialised").exists() {
        return Ok(stages);
    }
    let tree = read(&session.fixup_dir().join("conflicted_tree"));
    for (path, sides) in conflicts {
        let scratch = stage_path(&stages, path, None);
        if let Some(dir) = scratch.parent() {
            fs::create_dir_all(dir)?;
        }
        for (n, label) in SIDES {
            // A missing stage means the file was added on one side only.
            let content = sides
                .get(&n)
                .and_then(|(_, oid)| repo.objects.contents(oid))
                .unwrap_or_default();
            fs::write(stage_path(&stages, path, Some(label)), content)?;
        }
        // The conflicted tree already has ordinary markers in it, so it's the right starting
        // point whether or not a merge tool shows up.
        fs::write(
            &scratch,
            repo.objects
                .contents(&format!("{tree}:{path}"))
                .unwrap_or_default(),
        )?;
    }
    write(&session.fixup_dir().join("materialised"), "1")?;
    Ok(stages)
}

/// Read the stage files back: (resolutions, paths still conflicted).
///
/// A resolution is `mode\toid\tpath`, with mode "0" for a file the resolution deletes. Called by
/// `--continue` as well as by `resolve`, so a hand edit needs no second command to be noticed.
///
/// What counts as resolved depends on what you were given. A marked-up file is resolved when the
/// markers are gone. A file merge-tree couldn't mark up (a binary one, where it writes one side
/// and calls it a conflict) has no markers to remove, so there the test is that you changed it at
/// all. Otherwise walking away would silently pick a side.
fn scan(
    repo: &Repo,
    session: &Session,
    conflicts: &Conflicts,
) -> Result<(Vec<String>, Vec<String>)> {
    let stages = session.fixup_dir().join("stages");
    if !session.fixup_dir().join("materialised").exists() {
        return Ok((Vec::new(), conflicts.keys().cloned().collect()));
    }
    let tree = read(&session.fixup_dir().join("conflicted_tree"));
    let (mut resolved, mut outstanding) = (Vec::new(), Vec::new());
    for (path, sides) in conflicts {
        let scratch = stage_path(&stages, path, None);
        if !scratch.exists() {
            // Deleting it is a resolution too.
            resolved.push(format!("0\t{}\t{path}", "0".repeat(40)));
            continue;
        }
        let now = fs::read(&scratch)?;
        let given = repo
            .objects
            .contents(&format!("{tree}:{path}"))
            .unwrap_or_default();
        let done = if conflicted(&given) {
            !conflicted(&now)
        } else {
            now != given
        };
        if !done {
            outstanding.push(path.clone());
            continue;
        }
        let mode = sides
            .get(&2)
            .or_else(|| sides.get(&3))
            .map_or("100644", |(mode, _)| mode.as_str());
        let oid = repo
            .git([
                std::ffi::OsStr::new("hash-object"),
                "-w".as_ref(),
                scratch.as_os_str(),
            ])
            .out()?;
        resolved.push(format!("{mode}\t{oid}\t{path}"));
    }
    Ok((resolved, outstanding))
}

#[allow(clippy::too_many_arguments)]
fn save_conflict(
    repo: &Repo,
    session: &Session,
    stage: &str,
    target: &str,
    current: &str,
    done: &str,
    todo: &[String],
    tree: &str,
    conflicts: &Conflicts,
) -> Result<()> {
    let d = session.fixup_dir();
    fs::create_dir_all(&d)?;
    write(&d.join("stage"), stage)?;
    write(&d.join("target"), target)?;
    write(&d.join("current"), current)?;
    write(&d.join("done"), done)?;
    write(&d.join("todo"), &todo.join("\n"))?;
    write(&d.join("conflicted_tree"), tree)?;
    let lines: Vec<String> = conflicts
        .iter()
        .flat_map(|(path, stages)| {
            stages
                .iter()
                .map(move |(n, (mode, oid))| format!("{n}\t{mode}\t{oid}\t{path}"))
        })
        .collect();
    write(&d.join("conflicts"), &lines.join("\n"))?;
    // A fresh conflict, so any resolution of the previous one is gone with it.
    let _ = fs::remove_file(d.join("materialised"));
    let _ = fs::remove_dir_all(d.join("stages"));
    materialise(repo, session, conflicts)?;
    Ok(())
}

fn read_stages(session: &Session) -> Conflicts {
    let mut out = Conflicts::new();
    for line in read(&session.fixup_dir().join("conflicts")).lines() {
        let fields: Vec<&str> = line.splitn(4, '\t').collect();
        let [n, mode, oid, path] = fields[..] else {
            continue;
        };
        out.entry(path.to_string())
            .or_default()
            .insert(n.parse().unwrap_or(0), (mode.to_string(), oid.to_string()));
    }
    out
}

fn report_conflict(
    repo: &Repo,
    session: &Session,
    conflicts: &Conflicts,
    step: u32,
    total: u32,
    into: &str,
    later_range: Option<&str>,
) -> Result<()> {
    say!("fixup: conflict folding into \"{into}\"  (step {step} of {total})");
    for path in conflicts.keys() {
        say!("  {path}");
    }
    if let Some(later) = later_range {
        for path in conflicts.keys() {
            for subject in repo
                .git(["log", "--format=%s", later, "--", path])
                .out()?
                .lines()
            {
                // A fold conflict implies a replay conflict: the commit that made this conflict
                // will hit it again on its way back.
                say!(
                    "\n  \"{subject}\" also changes {path}, so this will conflict again on replay."
                );
                say!("  If the change belongs there, abort and fix up \"{subject}\" instead.");
            }
        }
    }
    say!("\n  resolve:  curate resolve   (or edit the marked-up files in");
    say!(
        "            {})",
        session.fixup_dir().join("stages").display()
    );
    say!("  then:     curate fixup --continue");
    Ok(())
}

/// Replay the rest of the clean line onto a rebuilt commit. The new tip, or None and the exit
/// code when it stopped on a conflict.
fn replay(
    repo: &Repo,
    session: &Session,
    mut new: String,
    mut todo: &[String],
) -> Result<Option<String>> {
    while let Some(y) = todo.first() {
        // Everything in `todo` is above the target, so it has a parent.
        let (tree, conflicts) = merge_tree(&repo.runner, &format!("{y}^"), y, &new)?;
        if let Some(conflicts) = conflicts.filter(|c| !c.is_empty()) {
            let target = read(&session.fixup_dir().join("target"));
            save_conflict(
                repo, session, "replay", &target, y, &new, todo, &tree, &conflicts,
            )?;
            report_conflict(
                repo,
                session,
                &conflicts,
                2,
                2,
                &repo.objects.subject(y),
                None,
            )?;
            return Ok(None);
        }
        let (env, message) = metadata(&repo.runner, y)?;
        new = commit_tree(&repo.runner, &tree, &[new], &message, &env, true)?;
        todo = &todo[1..];
    }
    Ok(Some(new))
}

fn finish(repo: &Repo, session: &Session, new: &str) -> Result<i32> {
    repo.git(["update-ref", &session.clean, new]).out()?;
    // Only matters when a conflict was resolved, since then the rebuilt tip's tree is no longer
    // the approved tree. Cheap, and always correct.
    repo.git(["reset", "--mixed", "-q", &session.clean]).out()?;
    session.record(repo, repo.mode())?;
    say!("fixup: {} is now {}", named(&session.clean), abbrev(new, 8));
    Ok(0)
}

pub fn fixup(repo: &Repo, args: &Args) -> Result<i32> {
    let Some(session) = repo.session() else {
        return Err(Refused("no review here.".into()));
    };
    let has = |flag: &str| args.has(flag);

    if has("--abort") {
        if !session.fixup_pending() {
            return Err(Refused("no fixup in progress".into()));
        }
        // Nothing to undo: no ref moved and no file was written.
        let _ = fs::remove_dir_all(session.fixup_dir());
        say!("fixup: aborted. Nothing had been written, so nothing was undone.");
        return Ok(0);
    }

    if repo.mode() != Mode::Read {
        return Err(Refused(
            "fixup folds in what you have approved, so it needs review mode: `curate read`".into(),
        ));
    }

    if has("--continue") {
        if !session.fixup_pending() {
            return Err(Refused("no fixup in progress".into()));
        }
        return continue_fixup(repo, &session);
    }

    if session.fixup_pending() {
        return Err(Refused(
            "a fixup is already paused. `curate fixup --continue` or `curate fixup --abort`."
                .into(),
        ));
    }

    let Some(named_target) = args.first() else {
        return Err(Refused("usage: curate fixup <commit>".into()));
    };

    let Some(clean_tip) = repo.objects.rev(&session.clean) else {
        return Err(Refused(format!(
            "the clean line {} no longer exists. `curate drop {}` to forget the review.",
            named(&session.clean),
            short(&session.working)
        )));
    };
    let Some(target) = repo.objects.rev(named_target) else {
        return Err(Refused(format!("cannot resolve {named_target}")));
    };
    if !repo
        .git(["merge-base", "--is-ancestor", &target, &clean_tip])
        .ok()
    {
        return Err(Refused(format!(
            "{} is not on the clean line ({}); there is nothing to fold it into",
            named_target.chars().take(8).collect::<String>(),
            named(&session.clean)
        )));
    }
    if !repo
        .git([
            "rev-list",
            "--min-parents=2",
            &format!("{target}..{clean_tip}"),
        ])
        .out()?
        .is_empty()
    {
        return Err(Refused(
            "the clean line is not linear between there and the tip; a merge cannot be replayed"
                .into(),
        ));
    }

    let approved = repo.git(["write-tree"]).out()?;
    if Some(&approved) == repo.objects.tree(&clean_tip).as_ref() {
        return Err(Refused(
            "nothing approved to fix up: the clean tip already has exactly what you have staged"
                .into(),
        ));
    }

    let (env, message) = metadata(&repo.runner, &target)?;

    if target == clean_tip {
        // An amend: no replay needed.
        let new = commit_tree(
            &repo.runner,
            &approved,
            &parents_of(&repo.runner, &target)?,
            &message,
            &env,
            true,
        )?;
        return finish(repo, &session, &new);
    }

    let todo: Vec<String> = repo
        .git(["rev-list", "--reverse", &format!("{target}..{clean_tip}")])
        .out()?
        .lines()
        .map(String::from)
        .collect();
    let fold = commit_tree(
        &repo.runner,
        &approved,
        std::slice::from_ref(&clean_tip),
        "fixup",
        &[],
        false,
    )?;

    let (tree, conflicts) = merge_tree(&repo.runner, &clean_tip, &target, &fold)?;
    if let Some(conflicts) = conflicts.filter(|c| !c.is_empty()) {
        save_conflict(
            repo, &session, "fold", &target, "", "", &todo, &tree, &conflicts,
        )?;
        let into = message
            .lines()
            .next()
            .map_or_else(|| abbrev(&target, 8).to_string(), String::from);
        report_conflict(
            repo,
            &session,
            &conflicts,
            1,
            2,
            &into,
            Some(&format!("{target}..{clean_tip}")),
        )?;
        return Ok(2);
    }
    let new = commit_tree(
        &repo.runner,
        &tree,
        &parents_of(&repo.runner, &target)?,
        &message,
        &env,
        true,
    )?;
    match replay(repo, &session, new, &todo)? {
        Some(rebuilt) => finish(repo, &session, &rebuilt),
        None => Ok(2),
    }
}

fn continue_fixup(repo: &Repo, session: &Session) -> Result<i32> {
    let state = fixup_state(session);
    let conflicts = read_stages(session);
    // Re-read the stage files rather than trusting what `resolve` recorded: you may have edited
    // them since, or instead. This is also the check that keeps conflict markers off the clean
    // line, which is the one branch that exists to not have any. git rebase refuses here for the
    // same reason.
    let (resolved, outstanding) = scan(repo, session, &conflicts)?;
    if !outstanding.is_empty() {
        return Err(Refused(format!(
            "still conflicted, so there is nothing to continue with:\n  {}\nResolve them in {} -- \
             `curate resolve` opens your merge tool, or edit the marked-up files there by hand.\n\
             `curate fixup --abort` drops the fixup; nothing has been written.",
            outstanding.join("\n  "),
            session.fixup_dir().join("stages").display()
        )));
    }

    let tmp = session.fixup_dir().join("index");
    let _ = fs::remove_file(&tmp);
    repo.git(["read-tree", &state.conflicted_tree])
        .index(&tmp)
        .out()?;
    for line in &resolved {
        let fields: Vec<&str> = line.splitn(3, '\t').collect();
        let [mode, oid, path] = fields[..] else {
            continue;
        };
        if mode == "0" {
            repo.git(["update-index", "--force-remove", path])
                .index(&tmp)
                .out()?;
        } else {
            repo.git([
                "update-index",
                "--cacheinfo",
                &format!("{mode},{oid},{path}"),
            ])
            .index(&tmp)
            .out()?;
        }
    }
    let tree = repo.git(["write-tree"]).index(&tmp).out()?;
    let _ = fs::remove_file(&tmp);

    let (new, todo) = if state.stage == "fold" {
        let (env, message) = metadata(&repo.runner, &state.target)?;
        (
            commit_tree(
                &repo.runner,
                &tree,
                &parents_of(&repo.runner, &state.target)?,
                &message,
                &env,
                true,
            )?,
            &state.todo[..],
        )
    } else {
        let (env, message) = metadata(&repo.runner, &state.current)?;
        let rest = state.todo.get(1..).unwrap_or_default();
        (
            commit_tree(
                &repo.runner,
                &tree,
                std::slice::from_ref(&state.done),
                &message,
                &env,
                true,
            )?,
            rest,
        )
    };

    let _ = fs::remove_dir_all(session.fixup_dir());
    match replay(repo, session, new, todo)? {
        Some(rebuilt) => finish(repo, session, &rebuilt),
        None => Ok(2),
    }
}

pub fn resolve(repo: &Repo) -> Result<i32> {
    let Some(session) = repo.session().filter(Session::fixup_pending) else {
        return Err(Refused("no conflict to resolve".into()));
    };

    let conflicts = read_stages(&session);
    let stages = materialise(repo, &session, &conflicts)?;
    let tool = repo.git(["config", "merge.tool"]).out_anyway();
    let cmd = if tool.is_empty() {
        String::new()
    } else {
        repo.git(["config", &format!("mergetool.{tool}.cmd")])
            .out_anyway()
    };

    for path in conflicts.keys() {
        let scratch = stage_path(&stages, path, None);
        // Already dealt with: leave it alone.
        if cmd.is_empty() || !scratch.exists() || !conflicted(&fs::read(&scratch)?) {
            continue;
        }
        let mut command = Command::new("sh");
        command.args(["-c", &cmd]).current_dir(repo.runner.dir());
        for (_, label) in SIDES {
            command.env(label, stage_path(&stages, path, Some(label)));
        }
        command.env("MERGED", &scratch);
        if let Some(dir) = repo.runner.git_dir() {
            command.env("GIT_DIR", dir);
        }
        let argv = vec!["sh".to_string(), "-c".into(), cmd.clone()];
        timing::timed(argv, || command.status())?;
    }

    let (resolved, outstanding) = scan(repo, &session, &conflicts)?;
    if cmd.is_empty() {
        say!("resolve: no merge tool configured (`git config merge.tool`).");
        say!("         The three sides, and the marked-up file, are in");
        say!("         {}", stages.display());
        say!("         Edit the marked-up file there; `--continue` reads it back.");
    }
    let still = if outstanding.is_empty() {
        String::new()
    } else {
        format!("; still conflicted: {}", outstanding.join(", "))
    };
    say!(
        "resolve: {} of {} resolved{still}",
        resolved.len(),
        conflicts.len()
    );
    say!("then:    curate fixup --continue");
    Ok(0)
}
