//! Behaviours of git the design rests on. These do not touch the tool.

mod harness;

/// Behaviours of git the design depends on. They do not touch the tool.
///
/// A second index file is invisible to the first. Hunk staging honours it. merge-tree merges and
/// conflicts without a working tree, atomically. commit-tree loses authorship unless told.
/// Review refs collide on slashes. post-index-change fires when an editor stages. rebase refuses
/// a dirty tree.
///
/// If one of these fails, the design is wrong rather than the implementation. That is why they
/// live in this file.
mod git_assumptions {
    use super::harness::{Case, run};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    /// A repository, without starting a review in it.
    fn set_up() -> Case {
        Case::new()
    }

    /// GIT_INDEX_FILE is the whole basis of "a second staging area".
    #[test]
    fn a_second_index_file_is_invisible_to_the_first() {
        let t = set_up();
        let r = &t.repo;
        r.write("a.txt", "A\n");
        r.write("b.txt", "B\n");
        r.commit_all("base");
        r.write("a.txt", "A changed\n");
        r.write("b.txt", "B changed\n");
        let other = r.path.join(".git/other-index");
        let other = other.to_str().unwrap();
        r.git_env(&["read-tree", "HEAD"], &[("GIT_INDEX_FILE", other)]);
        r.git_env(&["add", "a.txt"], &[("GIT_INDEX_FILE", other)]);
        assert_ne!(r.index_tree(Some(other)), r.tree_of("HEAD"));
        assert_eq!(
            r.index_tree(None),
            r.tree_of("HEAD"),
            "the repo's own index moved"
        );
    }

    /// Approving half a file has to work, or the model loses hunk granularity.
    #[test]
    fn hunk_level_staging_honours_a_second_index() {
        let t = set_up();
        let r = &t.repo;
        let mut lines: Vec<String> = (1..=40).map(|i| format!("{i}\n")).collect();
        r.write("f.txt", &lines.concat());
        r.commit_all("base");
        // Far apart, so two hunks.
        lines[0] = "FIRST\n".into();
        lines[39] = "LAST\n".into();
        r.write("f.txt", &lines.concat());
        let other = r.path.join(".git/other-index");
        let other = other.to_str().unwrap();
        r.git_env(&["read-tree", "HEAD"], &[("GIT_INDEX_FILE", other)]);
        run(
            Command::new("git")
                .arg("-C")
                .arg(&r.path)
                .args(["add", "-p"])
                .env("GIT_INDEX_FILE", other),
            Some(b"y\nn\n"),
        );
        let staged = r.git_env(&["diff", "--cached", "HEAD"], &[("GIT_INDEX_FILE", other)]);
        assert!(staged.contains("+FIRST"), "{staged}");
        assert!(
            !staged.contains("+LAST"),
            "both hunks were approved; splitting failed"
        );
    }

    /// git merge-tree --write-tree is why fixup needs no checkout.
    #[test]
    fn merge_tree_merges_without_a_working_tree() {
        let t = set_up();
        let r = &t.repo;
        r.write("f.txt", "one\n");
        let base = r.commit_all("c0");
        r.write("f.txt", "two\n");
        let ours = r.commit_all("c1");
        let theirs = r.git(&[
            "commit-tree",
            &r.tree_of(&base),
            "-p",
            &base,
            "-m",
            "sibling",
        ]);
        let merged = r.git(&[
            "merge-tree",
            "--write-tree",
            &format!("--merge-base={base}"),
            &ours,
            &theirs,
        ]);
        assert!(!merged.is_empty());
        let leaked: Vec<_> = fs::read_dir(r.path.join(".git"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("MERGE_"))
            .collect();
        assert!(leaked.is_empty(), "merge state leaked: {leaked:?}");
    }

    /// On conflict: exit 1, three stages, a tree with markers, nothing written.
    #[test]
    fn merge_tree_reports_conflicts_atomically() {
        let t = set_up();
        let r = &t.repo;
        r.write("f.txt", "one\n");
        let base = r.commit_all("c0");
        r.write("f.txt", "two\n");
        let ours = r.commit_all("c1");
        let conflicting = r.blob("CONFLICTING\n");
        let idx = r.path.join(".git/tmp-index");
        let idx = idx.to_str().unwrap();
        r.git_env(&["read-tree", &base], &[("GIT_INDEX_FILE", idx)]);
        r.git_env(
            &[
                "update-index",
                "--cacheinfo",
                &format!("100644,{conflicting},f.txt"),
            ],
            &[("GIT_INDEX_FILE", idx)],
        );
        let theirs = r.git(&[
            "commit-tree",
            &r.index_tree(Some(idx)),
            "-p",
            &base,
            "-m",
            "x",
        ]);
        let refs_before = r.git(&["for-each-ref"]);
        let result = r.git_ran(&[
            "merge-tree",
            "--write-tree",
            &format!("--merge-base={base}"),
            &ours,
            &theirs,
        ]);
        assert_eq!(result.code, 1);
        let lines: Vec<&str> = result.stdout.lines().collect();
        let (tree, stages) = (lines[0], lines[1..].iter().filter(|l| l.contains('\t')));
        let mut numbers: Vec<&str> = stages
            .map(|l| l.split_whitespace().nth(2).unwrap())
            .collect();
        numbers.sort();
        numbers.dedup();
        assert_eq!(numbers, ["1", "2", "3"]);
        assert!(r.file_at(tree, "f.txt").contains("<<<<<<<"));
        assert_eq!(
            r.git(&["for-each-ref"]),
            refs_before,
            "a ref moved on conflict"
        );
    }

    /// Rebuilding the clean line must preserve the author, or it steals credit.
    #[test]
    fn commit_tree_loses_authorship_unless_told() {
        let t = set_up();
        let r = &t.repo;
        r.write("f.txt", "x\n");
        r.git(&["add", "-A"]);
        let author = [
            ("GIT_AUTHOR_NAME", "Ada"),
            ("GIT_AUTHOR_EMAIL", "ada@example.com"),
            ("GIT_AUTHOR_DATE", "2020-01-02T03:04:05+00:00"),
        ];
        r.git_env(&["commit", "-q", "-m", "original"], &author);
        let original = r.git(&["rev-parse", "HEAD"]);
        let tree = r.tree_of(&original);
        let naive = r.git(&["commit-tree", &tree, "-m", "original"]);
        assert_ne!(
            r.git(&["log", "-1", "--format=%ae", &naive]),
            "ada@example.com"
        );
        let kept = r.git_env(&["commit-tree", &tree, "-m", "original"], &author);
        assert_eq!(
            r.git(&["log", "-1", "--format=%ae", &kept]),
            "ada@example.com"
        );
        assert_eq!(
            r.git(&["log", "-1", "--format=%ce", &kept]),
            "test@example.com",
            "the committer should be whoever ran the fixup"
        );
    }

    /// Why session names are encoded: two legal branch names, one impossible pair.
    #[test]
    fn curate_refs_collide_on_slashes() {
        let t = set_up();
        let r = &t.repo;
        r.write("f.txt", "x\n");
        r.commit_all("c0");
        let tree = r.tree_of("HEAD");
        let a = r.git(&["commit-tree", &tree, "-m", "a"]);
        r.git(&["update-ref", "refs/curate/agent/foo", &a]);
        let b = r.git(&["commit-tree", &tree, "-m", "b"]);
        let result = r.git_ran(&["update-ref", "refs/curate/agent", &b]);
        assert_ne!(result.code, 0);
        assert!(
            result.stderr.to_lowercase().contains("cannot"),
            "{}",
            result.stderr
        );
    }

    /// The hook that makes approvals durable the instant they are made.
    #[test]
    fn post_index_change_fires_when_an_editor_stages() {
        let t = set_up();
        let r = &t.repo;
        let log = r.path.join("hook.log");
        let hook = r.path.join(".git/hooks/post-index-change");
        fs::write(
            &hook,
            format!("#!/bin/sh\necho fired >> {}\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        r.write("f.txt", "one\n");
        r.commit_all("c0");
        r.write("f.txt", "one\ntwo\n");
        fs::write(&log, "").unwrap();
        r.git(&["add", "f.txt"]); // staging a whole file
        let patch = r.path.join("p.patch");
        assert!(fs::read_to_string(&log).unwrap().contains("fired"));
        fs::write(&log, "").unwrap();
        r.git(&["reset", "-q"]);
        fs::write(&patch, r.git_raw(&["diff"])).unwrap();
        if !fs::read_to_string(&patch).unwrap().trim().is_empty() {
            r.git(&["apply", "--cached", patch.to_str().unwrap()]); // staging one hunk
            assert!(fs::read_to_string(&log).unwrap().contains("fired"));
        }
    }

    /// Nothing should turn autostash on. Committing is the answer.
    #[test]
    fn rebase_refuses_a_dirty_tree_by_default() {
        let t = set_up();
        let r = &t.repo;
        let autostash = r.git_ran(&["config", "--get", "rebase.autoStash"]);
        assert_eq!(autostash.stdout.trim(), "");
        r.write("f.txt", "one\n");
        r.commit_all("c0");
        r.git(&["branch", "other"]);
        r.write("f.txt", "two\n");
        r.commit_all("c1");
        r.git(&["checkout", "-q", "other"]);
        r.write("g.txt", "x\n");
        r.commit_all("c2");
        r.write("g.txt", "uncommitted\n");
        let result = r.git_ran(&["rebase", "wip"]);
        assert_ne!(result.code, 0);
        let said = format!("{}{}", result.stderr, result.stdout).to_lowercase();
        assert!(said.contains("commit or stash"), "{said}");
    }
}
