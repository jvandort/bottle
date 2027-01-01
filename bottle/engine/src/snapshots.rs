//! Snapshots: what a paused thread keeps of its bottle, in an archive per mount and one per agent.
//!
//! Each mount is archived the same way, by its path in the bottle: `workspace-app.tar.gz` is
//! /workspace/app (and `workspace.tar.gz` /workspace, an older thread's), `notes.tar.gz` /notes, and
//! `repo-notes.tar.gz` and `global-notes.tar.gz` the notes it shares (a snapshot from before one of
//! them has none, and a resume then checks it out afresh). An
//! archive holds the checkout's `.git` (config, HEAD, the index, every ref, the stash, the reflog,
//! the worktrees' own, and the objects the bottle made itself -- the ones it borrows from the repo
//! through alternates aren't copied), and of the checkout and each of its worktrees, wherever it
//! is, only what git can't give back: files changed from the index, and untracked ones that aren't
//! ignored, a repo of another's among them, whole. A worktree in the checkout is a root of its own,
//! not untracked files of the checkout's. Ignored files (build outputs, node_modules) are left out:
//! they can be huge, and rebuilding them is cheaper than carrying them. The files the index has as
//! they are come back from the index (rebuild), as do the deleted ones, deleted again from a list
//! each root's git directory keeps in the archive, `bottle-deleted` (`folio-deleted` in one folio
//! took, before bottle was renamed from it); a snapshot from before has no list, and every file in
//! its archive, so it's rebuilt from nothing. The new bottle mounts the same repo at the same path,
//! so the alternates file still points at the objects it borrows. A worktree outside the checkout
//! is archived by its path, and comes back there.
//!
//! Each agent the bottle has is archived by its feature's name, the directory its feature says it
//! keeps its state in, less what that says to leave out. `claude.tar.gz` is ~/.claude, less what's
//! only cache: the conversation, its subagents and memory, /rewind's file history, the prompt
//! history, and settings.json, with the choices made in the thread (`/model` and the like).
//! settings.json comes back whole, over the one the claude feature wrote into the new image, so a
//! change to that feature's options since reaches a thread only when it's started afresh; the
//! feature rarely changes, and threads don't live long. Leaving out by name means a new kind of
//! Claude Code state is kept without anyone having to notice it. The archive of an agent the bottle
//! hasn't any more is kept from the snapshot before, for a bottle that has it again.
//!
//! `taken`, an empty file, is written once the agents are archived. Every snapshot has it, and its
//! time is the snapshot's. A snapshot from before there was a `taken` has `claude.tar.gz` for that,
//! whatever its bottle had.
//!
//! Restoring them gets back the exact checkouts and conversation; a pause loses only running
//! processes. A restored checkout is then pointed at the new bottle's objects and remotes
//! (repoint), which bottle says where they are: a snapshot from an older bottle had them elsewhere.
//! Archives travel over `bottle-runner vm exec`, never a mount. The scripts are POSIX sh, and `tar` either
//! GNU's or BSD's.
//!
//! An archive is the agent's, made in a bottle it controls, so on this machine it's only ever
//! copied, and read through to check it's whole: never unpacked, and never run git in. A repo's own
//! config can make git run commands (`core.fsmonitor`, a filter driver), so git run on the agent's
//! `.git` here would be running the agent's commands outside the sandbox. What bottle needs to know
//! about a paused thread's checkouts of the repos it works in -- what in them was never pushed -- it
//! records in the bottle at pause, as `work.txt` for its own repo's, and by its path for another's
//! (`work-workspace-app.txt` for /workspace/app).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::features::{self, AgentState};
use crate::shell::quote as q;

/// What every snapshot has, written as it's taken.
pub const TAKEN: &str = "taken";
/// What one from before TAKEN has in its place.
const CLAUDE_ARCHIVE: &str = "claude.tar.gz";
/// What a checkout's archive's name ends in, and an agent's.
const ARCHIVE: &str = ".tar.gz";
/// The workspace's branches and whether it had changes, as the bottle saw them at pause.
pub const WORK: &str = "work.txt";
/// What the name of the same of another repo's checkout begins with.
const OTHER_WORK: &str = "work-";

/// The name of the archive of the checkout at `path` in a bottle: its path without the leading /,
/// each further / a -. So /notes's is notes.tar.gz, and /workspace/app's workspace-app.tar.gz.
pub fn archive_name(path: &str) -> String {
    format!(
        "{}{ARCHIVE}",
        path.trim_start_matches('/').replace('/', "-")
    )
}

/// The name of the work found in the checkout at `path` of a repo beside the thread's own, whose is
/// WORK: /workspace/app's is work-workspace-app.txt.
pub fn work_name(path: &str) -> String {
    format!(
        "{OTHER_WORK}{}.txt",
        path.trim_start_matches('/').replace('/', "-")
    )
}

/// The name of the archive of agent `id`.
pub fn agent_archive(id: &str) -> String {
    format!("{id}{ARCHIVE}")
}

/// Whether `name`, a file in a thread's slot, is there for one checkout, and goes when the thread
/// no longer has it: any archive but an agent's, or the work found in another repo's.
pub fn is_a_checkouts(name: &str) -> bool {
    match name.strip_suffix(ARCHIVE) {
        Some(id) => !features::agents().iter().any(|a| a == id),
        None => name.starts_with(OTHER_WORK),
    }
}

/// The file in `slot` that's there if a snapshot is, and was written as it was taken.
pub fn taken(slot: &Path) -> Option<PathBuf> {
    [TAKEN, CLAUDE_ARCHIVE]
        .iter()
        .map(|name| slot.join(name))
        .find(|file| file.exists())
}

/// Writes `workspace`'s archive to stdout. Tracked files since deleted are skipped, and so are
/// untracked files bigger than `max` bytes, if it's given.
pub fn workspace_out(workspace: &str, max: Option<u64>) -> String {
    let max = max.map(|m| m.to_string()).unwrap_or_default();
    format!("p={}\nm={max}\n{WORKSPACE_OUT}", q(workspace))
}

/// The checkout at $p's archive: its .git, and each root's files that git can't give back (see the
/// module's doc), a worktree's in the checkout by their paths in it, and one's elsewhere by its own.
/// tar is given no directory but .git and a repo of another's, so nothing ignored comes along. With
/// $m, an untracked file bigger than $m bytes is left out, but a changed tracked one never is. A
/// repo of another's is still taken whole.
const WORKSPACE_OUT: &str = r#"t=$(mktemp -d) || exit 1
trap 'rm -rf "$t"' EXIT
cd "$p" || exit 1
git worktree list --porcelain 2>/dev/null | sed -n 's/^worktree //p' | while IFS= read -r r; do
  if [ "$r" != "$p" ] && [ -e "$r/.git" ]; then printf '%s\n' "$r"; fi
done > "$t/roots"
root() {
  ( cd "$1" || exit 0
    d=$(git rev-parse --absolute-git-dir) || exit 0
    printf '%s\n' "$d" >> "$t/dirs"
    git update-index -q --refresh >/dev/null 2>&1
    git ls-files -z -d > "$d/bottle-deleted"
    git ls-files -z -m | xargs -0 sh -c "$keep" sh "$1" "$2" "$t/roots" ""
    git ls-files -z -o --exclude-standard | xargs -0 sh -c "$keep" sh "$1" "$2" "$t/roots" "$m" )
}
keep='r=$1 x=$2 roots=$3 m=$4; shift 4
for f do
  if [ -d "$f" ] && [ ! -L "$f" ] && grep -qxF -- "$r/${f%/}" "$roots"; then continue; fi
  if [ -n "$m" ] && [ -f "$f" ] && [ ! -L "$f" ] && [ -n "$(find "./$f" -prune -size +"$m"c)" ]; then continue; fi
  if [ -e "$f" ] || [ -L "$f" ]; then printf "%s%s\0" "$x" "$f"; fi
done'
printf '.git\0' > "$t/list"
root "$p" "" >> "$t/list"
while IFS= read -r r; do
  case $r in "$p"/*) x=${r#"$p"/}/ ;; *) x=$r/ ;; esac
  printf '%s.git\0' "$x" >> "$t/list"
  root "$r" "$x" >> "$t/list"
done < "$t/roots"
tar -czPf - --null -T "$t/list"
s=$?
while IFS= read -r d; do rm -f "$d/bottle-deleted"; done < "$t/dirs"
exit $s"#;

/// Replaces `workspace` with the archive on stdin: a worktree elsewhere goes back to its path.
pub fn workspace_in(workspace: &str) -> String {
    format!("cd {workspace} && find . -mindepth 1 -maxdepth 1 -exec rm -rf {{}} + && tar -xzPf -")
}

/// Gives back the files of the checkout at `workspace`, and of its worktrees, that its archive left
/// to the index, once it's restored and repointed (the objects are the new bottle's), and deletes
/// again the ones it had deleted. A root without its list is from before, and has every file.
///
/// Only the missing files are written, so it exits 0 and git keeps what -u notes of each: with -a,
/// one there already fails it, and every file has to be read again to refresh the index. One it
/// can't write, of a merge under way, does too.
pub fn rebuild(workspace: &str) -> String {
    format!("p={}\n{}\n{REBUILD}", q(workspace), crate::timing::AT)
}

const REBUILD: &str = r#"cd "$p" 2>/dev/null && [ -e .git ] || exit 0
rebuild() {
  ( cd "$1" || exit 0
    d=$(git rev-parse --absolute-git-dir) || exit 0
    l=$d/bottle-deleted
    [ -f "$l" ] || l=$d/folio-deleted
    [ -f "$l" ] || exit 0
    at
    git ls-files -z -d | git -c checkout.workers=0 checkout-index -u -q -z --stdin 2>/dev/null ||
      git update-index -q --refresh >/dev/null 2>&1
    at "writing the files of $1"
    xargs -0 rm -f -- < "$l"
    rm -f "$l"
    exit 0 )
}
rebuild "$p"
git worktree list --porcelain | sed -n 's/^worktree //p' | while IFS= read -r r; do
  if [ "$r" != "$p" ] && [ -e "$r/.git" ]; then rebuild "$r"; fi
done"#;

/// Points the checkout at `path` at its bottle's objects and remotes' URLs, as bottle's status
/// gives them. None: its objects were fetched, so they're all in the snapshot's .git.
///
/// One that was fetched and is mounted now has its own copy of what it can borrow, which every
/// snapshot would keep. So its packs are made again without that, once, as it has alternates from
/// then on (slim). It's as good a checkout without, so a failure is let be. One
/// fetched without its old files' contents has them all now, and is an ordinary checkout again (whole).
pub fn repoint(path: &str, objects: Option<&str>, urls: &BTreeMap<String, String>) -> String {
    let alternates = format!("{}/.git/objects/info/alternates", q(path));
    let mut lines = vec![
        "set -e".to_string(),
        match objects {
            Some(objects) => format!(
                "owned=; [ -s {alternates} ] || owned=1; echo {} > {alternates}; \
                 if [ -n \"$owned\" ]; then {whole}; {slim}; fi",
                q(objects),
                whole = whole(path),
                slim = slim(path, objects)
            ),
            // A snapshot of the checkout when it was mounted lacks what it borrowed.
            None => {
                format!("borrowed=; if [ -e {alternates} ]; then rm {alternates}; borrowed=1; fi")
            }
        },
    ];
    for (name, url) in urls {
        lines.push(format!(
            "git -C {p} remote set-url {n} {u} 2>/dev/null || git -C {p} remote add {n} {u}",
            p = q(path),
            n = q(name),
            u = q(url)
        ));
    }
    // So it's fetched whole, as a clone would, from each remote: a fetch alone would take what's
    // missing as there. Not from a remote with no refs (a lane nobody has pushed to), which
    // ls-remote says by exiting 2: git asks it for a pack anyway, and over HTTP fails with
    // "expected 'packfile'" (over file:// it hangs). Any other failure, the fetch says.
    if objects.is_none() && !urls.is_empty() {
        let fetches: Vec<String> = urls
            .keys()
            .map(|n| {
                format!(
                    "s=0; git -C {p} ls-remote -q --exit-code {n} >/dev/null || s=$?; \
                     if [ $s != 2 ]; then git -C {p} fetch -q --refetch {n}; fi",
                    p = q(path),
                    n = q(n)
                )
            })
            .collect();
        lines.push(format!(
            "if [ -n \"$borrowed\" ]; then {}; fi",
            fetches.join("; ")
        ));
    }
    lines.join("\n")
}

/// Has git take the checkout at `path` for a whole one, which has all its objects or borrows them, not
/// one that leaves some out and asks its remotes for them.
fn whole(path: &str) -> String {
    format!(
        "git -C {p} config --name-only --get-regexp '^remote[.].*[.](promisor|partialclonefilter)$' | \
         while IFS= read -r k; do git -C {p} config --unset-all \"$k\" || true; done; \
         rm -f {p}/.git/objects/pack/*.promisor",
        p = q(path)
    )
}

/// Makes the packs of the checkout at `path` again with only what `objects`, which it borrows, lacks,
/// whether or not anything refers to it. Its own packs go only once every step before has worked.
///
/// `git repack -a -d -l -k` does it too, but walks the whole history, and looks for each object among
/// the loose ones of `objects`, a file at a time over the mount: 80s for one with 2.7 million
/// objects, where asking `objects` for them takes 2s.
fn slim(path: &str, objects: &str) -> String {
    format!("p={} o={}\n{SLIM}", q(path), q(objects))
}

const SLIM: &str = r#"( cd "$p/.git/objects/pack" && t=$(mktemp -d) || exit 0
  trap 'rm -rf "$t"' EXIT
  for i in pack-*.idx; do
    [ -e "$i" ] || continue
    echo "${i%.idx}" >> "$t/packs"
    git show-index < "$i" > "$t/index" && cut -d' ' -f2 "$t/index" >> "$t/has" || exit 0
  done
  [ -s "$t/has" ] || exit 0
  GIT_NO_REPLACE_OBJECTS=1 GIT_OBJECT_DIRECTORY=$o \
    git cat-file --buffer --batch-check='%(objectname)' < "$t/has" > "$t/found" || exit 0
  [ $(wc -l < "$t/found") = $(wc -l < "$t/has") ] || exit 0
  sed -n 's/ missing$//p' "$t/found" > "$t/own"
  made=$(git pack-objects -q --non-empty ./pack < "$t/own") || exit 0
  [ -n "$made" ] || [ ! -s "$t/own" ] || exit 0
  rm -f multi-pack-index*
  while IFS= read -r k; do
    [ "$k" = "pack-$made" ] || rm -f "$k".*
  done < "$t/packs"
  git prune-packed -q
) || true"#;

/// Writes an agent's archive to stdout.
pub fn agent_out(state: &AgentState) -> String {
    let excludes: String = (state.exclude.iter())
        .map(|n| format!("--exclude='./{n}' "))
        .collect();
    format!("{} && tar -czf - {excludes}.", agent_cd(state))
}

/// Puts the archive on stdin over what the agent has there.
pub fn agent_in(state: &AgentState) -> String {
    format!("{} && tar -xzf -", agent_cd(state))
}

fn agent_cd(state: &AgentState) -> String {
    let path = &state.path;
    format!("mkdir -p \"$HOME/{path}\" && cd \"$HOME/{path}\"")
}

/// Fail unless `path` is a whole gzipped tar: read to the end, every member.
pub fn check(path: &Path) -> Result<(), String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    read_through(path)
        .map_err(|e| format!("{name} came back incomplete ({e}); nothing was changed"))
}

fn read_through(path: &Path) -> std::io::Result<()> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(File::open(path)?));
    let mut sink = [0u8; 64 * 1024];
    let mut members = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        while entry.read(&mut sink)? > 0 {}
        members += 1;
    }
    // An empty or cut-short gzip stream reads as a tar with nothing in it: it's taken as broken.
    if members == 0 {
        return Err(std::io::Error::other("empty file"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_checkouts_archive_is_named_for_its_path_as_snapshots_always_named_them() {
        assert_eq!(archive_name("/workspace"), "workspace.tar.gz");
        assert_eq!(archive_name("/notes"), "notes.tar.gz");
        assert_eq!(archive_name("/repo-notes"), "repo-notes.tar.gz");
        assert_eq!(archive_name("/global-notes"), "global-notes.tar.gz");
        assert_eq!(archive_name("/workspace/app"), "workspace-app.tar.gz");
    }

    #[test]
    fn every_archive_in_a_slot_but_an_agents_is_a_checkouts_and_so_is_other_repos_work() {
        assert_eq!(work_name("/workspace/app"), "work-workspace-app.txt");
        assert!(is_a_checkouts("workspace.tar.gz"));
        assert!(is_a_checkouts("workspace-app.tar.gz"));
        assert!(is_a_checkouts(&work_name("/workspace/app")));
        assert!(!is_a_checkouts(&agent_archive("claude")));
        assert!(!is_a_checkouts(TAKEN));
        assert!(!is_a_checkouts(WORK));
        assert!(!is_a_checkouts("thread.json"));
    }

    #[test]
    fn the_scripts_are_as_they_were() {
        assert_eq!(
            workspace_out("/workspace", None),
            format!("p=/workspace\nm=\n{WORKSPACE_OUT}")
        );
        assert_eq!(
            workspace_out("/workspace", Some(8)),
            format!("p=/workspace\nm=8\n{WORKSPACE_OUT}")
        );
        assert_eq!(
            rebuild("/my work"),
            format!("p='/my work'\n{}\n{REBUILD}", crate::timing::AT)
        );
        assert_eq!(
            agent_out(&features::load("claude").unwrap().agent.unwrap().state),
            "mkdir -p \"$HOME/.claude\" && cd \"$HOME/.claude\" && tar -czf - --exclude='./CLAUDE.md' --exclude='./plugins' --exclude='./cache' --exclude='./telemetry' --exclude='./policy-limits*' --exclude='./remote-settings.json' --exclude='./backups' ."
        );
        let urls = BTreeMap::from([(
            "origin".to_string(),
            "http://git.bottle.internal/workspace/origin".to_string(),
        )]);
        assert_eq!(
            repoint("/workspace", Some("/mnt/objects/workspace"), &urls),
            format!(
                "set -e\nowned=; [ -s /workspace/.git/objects/info/alternates ] || owned=1; echo /mnt/objects/workspace > /workspace/.git/objects/info/alternates; if [ -n \"$owned\" ]; then git -C /workspace config --name-only --get-regexp '^remote[.].*[.](promisor|partialclonefilter)$' | while IFS= read -r k; do git -C /workspace config --unset-all \"$k\" || true; done; rm -f /workspace/.git/objects/pack/*.promisor; p=/workspace o=/mnt/objects/workspace\n{SLIM}; fi\ngit -C /workspace remote set-url origin http://git.bottle.internal/workspace/origin 2>/dev/null || git -C /workspace remote add origin http://git.bottle.internal/workspace/origin"
            )
        );
        // Fetched, its objects are all its own; a snapshot from when it was mounted has them back.
        assert!(repoint("/repo-notes", None, &BTreeMap::new()).starts_with(
            "set -e\nborrowed=; if [ -e /repo-notes/.git/objects/info/alternates ]; then rm"
        ));
    }

    /// The files of the archive of the checkout at `p`, untracked ones over `max` left out.
    fn archived(p: &Path, max: Option<u64>) -> Vec<String> {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(workspace_out(&p.to_string_lossy(), max))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut tar = std::process::Command::new("tar")
            .arg("-tzf")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        tar.stdin.take().unwrap().write_all(&out.stdout).unwrap();
        let listed = tar.wait_with_output().unwrap();
        let mut files: Vec<String> = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter(|l| !l.starts_with(".git"))
            .map(String::from)
            .collect();
        files.sort();
        files
    }

    #[test]
    fn an_untracked_file_over_the_limit_is_left_out_but_a_changed_one_never_is() {
        let _env = crate::tempdir::isolated();
        let tmp = crate::tempdir::Dir::new();
        let p = crate::tempdir::repo(&tmp.path().join("w"));
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&p)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        std::fs::write(p.join("tracked"), "small").unwrap();
        git(&["add", "tracked"]);
        git(&[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@x",
            "commit",
            "-q",
            "-m",
            "t",
        ]);
        std::fs::write(p.join("tracked"), "x".repeat(200)).unwrap();
        std::fs::write(p.join("small"), "x".repeat(100)).unwrap();
        std::fs::write(p.join("big"), "x".repeat(101)).unwrap();
        std::fs::create_dir(p.join("-dir")).unwrap();
        std::fs::write(p.join("-dir/big"), "x".repeat(101)).unwrap();
        assert_eq!(archived(&p, Some(100)), ["small", "tracked"]);
        assert_eq!(archived(&p, None), ["-dir/big", "big", "small", "tracked"]);
    }

    /// A checkout a folio snapshot restored, as bottle was called then: its .git, with the list of
    /// what it had deleted under folio's name, and none of the files the index gives back.
    #[test]
    fn a_folio_snapshot_is_rebuilt_from_its_list() {
        let _env = crate::tempdir::isolated();
        let tmp = crate::tempdir::Dir::new();
        let p = crate::tempdir::repo(&tmp.path().join("w"));
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&p)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        for f in ["kept", "deleted"] {
            std::fs::write(p.join(f), f).unwrap();
        }
        git(&["add", "kept", "deleted"]);
        git(&[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@x",
            "commit",
            "-q",
            "-m",
            "t",
        ]);
        std::fs::remove_file(p.join("kept")).unwrap();
        std::fs::remove_file(p.join("deleted")).unwrap();
        std::fs::write(p.join(".git/folio-deleted"), "deleted\0").unwrap();

        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(rebuild(&p.to_string_lossy()))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        assert_eq!(std::fs::read_to_string(p.join("kept")).unwrap(), "kept");
        assert!(!p.join("deleted").exists());
        assert!(!p.join(".git/folio-deleted").exists());
    }

    /// The repoint of a fetched checkout, run on one whose snapshot was taken mounted.
    #[test]
    fn a_checkout_that_was_mounted_gets_back_what_it_borrowed() {
        // Its commits, without the config of whoever runs it, which could sign them.
        let _env = crate::tempdir::isolated();
        let tmp = crate::tempdir::Dir::new();
        let (host, notes) = (tmp.path().join("host"), tmp.path().join("notes"));
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "a")
                .env("GIT_AUTHOR_EMAIL", "a@x")
                .env("GIT_COMMITTER_NAME", "a")
                .env("GIT_COMMITTER_EMAIL", "a@x")
                .output()
                .unwrap();
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).to_string(),
            )
        };
        crate::tempdir::repo(&host);
        std::fs::create_dir(&notes).unwrap();
        assert!(git(&notes, &["init", "-q", "-b", "main"]).0);
        let alternates = notes.join(".git/objects/info/alternates");
        std::fs::write(
            &alternates,
            host.join(".git/objects").to_string_lossy().as_ref(),
        )
        .unwrap();
        let url = format!("file://{}", host.display());
        assert!(git(&notes, &["fetch", "-q", &url, "main"]).0);
        assert!(git(&notes, &["update-ref", "refs/heads/main", "FETCH_HEAD"]).0);
        assert!(git(&notes, &["commit", "-q", "--allow-empty", "-m", "a note"]).0);
        // The snapshot's alternates name the old bottle's mount, which the new one hasn't.
        std::fs::write(&alternates, "/mnt/objects/notes\n").unwrap();
        assert!(!git(&notes, &["log", "-q"]).0);
        // A lane nobody has pushed to: there's nothing to refetch from it.
        let empty = tmp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(git(&empty, &["init", "-q", "--bare"]).0);
        let urls = BTreeMap::from([
            ("host".to_string(), url),
            ("user".to_string(), format!("file://{}", empty.display())),
        ]);
        let script = repoint(&notes.to_string_lossy(), None, &urls);
        let ran = std::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .status()
            .unwrap();
        assert!(ran.success(), "{script}");
        assert!(!alternates.exists());
        assert!(git(&notes, &["fsck", "--connectivity-only"]).0);
        assert_eq!(git(&notes, &["log", "--format=%s"]).1.lines().count(), 2);
    }

    /// The repoint of a mounted checkout, run on one whose snapshot was taken fetched.
    #[test]
    fn a_checkout_that_was_fetched_keeps_only_what_it_cant_borrow_once_mounted() {
        once_mounted(&[]);
    }

    #[test]
    fn so_does_one_fetched_without_its_old_files_contents_and_it_has_them_then() {
        once_mounted(&["--filter=blob:none"]);
    }

    /// A checkout fetched `how`, mounted.
    fn once_mounted(how: &[&str]) {
        let _env = crate::tempdir::isolated();
        let tmp = crate::tempdir::Dir::new();
        let (host, there) = (tmp.path().join("host"), tmp.path().join("there"));
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=a", "-c", "user.email=a@x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        crate::tempdir::repo(&host);
        std::fs::write(host.join("file"), "old").unwrap();
        git(&host, &["add", "file"]);
        git(&host, &["commit", "-q", "-m", "old"]);
        let old = git(&host, &["rev-parse", "HEAD:file"]);
        std::fs::write(host.join("file"), "new").unwrap();
        git(&host, &["commit", "-q", "-a", "-m", "new"]);
        git(&host, &["config", "uploadpack.allowFilter", "true"]);
        // Loose, what it has isn't dropped from a checkout of it.
        git(&host, &["repack", "-q", "-a", "-d"]);
        std::fs::create_dir(&there).unwrap();
        git(&there, &["init", "-q", "-b", "main"]);
        let url = format!("file://{}", host.display());
        git(&there, &["remote", "add", "host", &url]);
        git(&there, &[&["fetch", "-q"], how, &["host"]].concat());
        git(&there, &["reset", "-q", "--hard", "host/main"]);
        let left_out = git(
            &there,
            &["rev-list", "--objects", "--all", "--missing=print"],
        );
        assert_eq!(left_out.contains(&format!("?{old}")), !how.is_empty());
        git(&there, &["commit", "-q", "--allow-empty", "-m", "its own"]);
        // What only the index and a stash have, and what nothing has.
        std::fs::write(there.join("stashed"), "stashed").unwrap();
        git(&there, &["add", "stashed"]);
        git(&there, &["stash", "-q"]);
        std::fs::write(there.join("staged"), "staged").unwrap();
        git(&there, &["add", "staged"]);
        std::fs::write(there.join("loose"), "loose").unwrap();
        let loose = git(&there, &["hash-object", "-w", "loose"]);
        // Whether it has the object itself, borrowing nothing.
        let alternates = there.join(".git/objects/info/alternates");
        let has = |object: &str| {
            let borrowed = std::fs::read(&alternates).ok();
            let _ = std::fs::remove_file(&alternates);
            let found = std::process::Command::new("git")
                .arg("-C")
                .arg(&there)
                .args(["cat-file", "-e", object])
                .status()
                .unwrap()
                .success();
            if let Some(borrowed) = borrowed {
                std::fs::write(&alternates, borrowed).unwrap();
            }
            found
        };
        let theirs = git(&host, &["rev-parse", "main"]);
        let ours = git(&there, &["rev-parse", "main"]);
        // Its own in a pack as well as loose.
        git(&there, &["repack", "-q", "-d"]);
        let late = git(&there, &["commit-tree", "-m", "late", "HEAD^{tree}"]);
        assert!(has(&theirs) && has(&ours));
        let objects = host.join(".git/objects");
        let script = repoint(
            &there.to_string_lossy(),
            Some(&objects.to_string_lossy()),
            &BTreeMap::new(),
        );
        let ran = std::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .status()
            .unwrap();
        assert!(ran.success(), "{script}");
        assert!(!has(&theirs));
        assert_eq!(git(&there, &["cat-file", "-p", &old]), "old");
        let config = std::fs::read_to_string(there.join(".git/config")).unwrap();
        assert!(
            !config.contains("promisor") && !config.contains("partial"),
            "{config}"
        );
        assert!(has(&ours) && has(&loose) && has(&late));
        assert_eq!(git(&there, &["show", ":staged"]), "staged");
        assert_eq!(git(&there, &["show", "stash@{0}:stashed"]), "stashed");
        git(&there, &["fsck", "--connectivity-only"]);
    }

    #[test]
    fn packs_are_kept_if_what_they_borrow_from_cant_be_asked_or_has_nothing_of_theirs() {
        let tmp = crate::tempdir::Dir::new();
        let (host, there) = (tmp.path().join("host"), tmp.path().join("there"));
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=a", "-c", "user.email=a@x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        crate::tempdir::repo(&host);
        crate::tempdir::repo(&there);
        std::fs::write(there.join("file"), "its own").unwrap();
        git(&there, &["add", "file"]);
        git(&there, &["commit", "-q", "-m", "its own"]);
        // Packed as slim packs it, so the pack it makes has the name of the one that's there.
        let run = |script: &str, path: &str| {
            let ran = std::process::Command::new("sh")
                .args(["-c", script])
                .env("PATH", path)
                .status()
                .unwrap();
            assert!(ran.success(), "{script}");
        };
        let path = std::env::var("PATH").unwrap();
        git(&there, &["repack", "-q", "-a", "-d"]);
        let script = slim(
            &there.to_string_lossy(),
            &host.join(".git/objects").to_string_lossy(),
        );
        let borrows = there.join(".git/objects/info/alternates");
        std::fs::write(
            &borrows,
            format!("{}\n", host.join(".git/objects").display()),
        )
        .unwrap();
        for _ in 0..3 {
            run(&script, &path);
            git(&there, &["fsck", "--strict"]);
            git(&there, &["cat-file", "-e", "HEAD:file"]);
        }
        // A git that fails at one of its steps, having said some of what it had to.
        let real = String::from_utf8(
            std::process::Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        for step in ["show-index", "cat-file", "pack-objects"] {
            let bin = tmp.path().join(step);
            std::fs::create_dir(&bin).unwrap();
            let fake = bin.join("git");
            std::fs::write(
                &fake,
                format!(
                    "#!/bin/sh\n[ \"$1\" != {step} ] || exit 1\nexec {} \"$@\"\n",
                    real.trim()
                ),
            )
            .unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            run(&script, &format!("{}:{path}", bin.display()));
            git(&there, &["cat-file", "-e", "HEAD:file"]);
            git(&there, &["fsck", "--strict"]);
        }
    }

    #[test]
    fn a_whole_archive_passes_and_a_cut_one_doesnt() {
        let tmp = crate::tempdir::Dir::new();
        let whole = tmp.path().join("claude.tar.gz");
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            File::create(&whole).unwrap(),
            Default::default(),
        ));
        let data = vec![7u8; 100_000];
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder.append_data(&mut header, "big", &data[..]).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        check(&whole).unwrap();
        let bytes = std::fs::read(&whole).unwrap();
        let cut = tmp.path().join("cut.tar.gz");
        File::create(&cut)
            .unwrap()
            .write_all(&bytes[..bytes.len() / 2])
            .unwrap();
        assert!(
            check(&cut)
                .unwrap_err()
                .starts_with("cut.tar.gz came back incomplete (")
        );
        let empty = tmp.path().join("claude.tar.gz.empty");
        File::create(&empty).unwrap();
        assert!(check(&empty).is_err());
    }
}
