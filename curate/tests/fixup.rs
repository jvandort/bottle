//! Folding approved changes into an existing clean commit.

mod harness;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// The names of files under `dir`, at any depth, that start with `prefix`.
fn names_starting(dir: &Path, prefix: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().unwrap().is_dir() {
            found.extend(names_starting(&entry.path(), prefix));
        } else if name.starts_with(prefix) {
            found.insert(name);
        }
    }
    found
}

mod fixup {
    use super::harness::{Case, run};

    struct Fixture {
        t: Case,
        clean: String,
        target: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        t.repo.write("seed.txt", "seed\n");
        let base = t.repo.commit_all("base");
        t.repo.write("a.txt", "A\nA more\n");
        t.repo.write("b.txt", "B\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.stage_hunk("a.txt", "A\nA more\n", "A\n"); // approve part of a.txt
        t.repo.git(&["commit", "-q", "-m", "Add feature A"]);
        t.repo.git(&["add", "b.txt"]);
        t.repo.git(&["commit", "-q", "-m", "Add feature B"]);
        let clean = t.repo.status_fields()["clean"].clone();
        let target = t.repo.git(&["rev-parse", &format!("{clean}~1")]);
        Fixture { t, clean, target }
    }

    #[test]
    fn absorbs_rather_than_appends() {
        let f = set_up();
        f.t.repo.git(&["add", "a.txt"]);
        assert_eq!(f.t.repo.curate(&["fixup", &f.target]).code, 0);
        assert_eq!(
            f.t.repo.log(&f.clean),
            ["Add feature B", "Add feature A", "base"]
        );
        assert_eq!(
            f.t.repo.file_at(&format!("{}~1", f.clean), "a.txt"),
            "A\nA more\n"
        );
    }

    /// Git hands its hooks GIT_INDEX_FILE, and a script may set it. The approved set is still
    /// the live index, never that one.
    #[test]
    fn an_inherited_index_file_is_not_what_it_folds_in() {
        let f = set_up();
        f.t.repo.git(&["add", "a.txt"]);
        let stranger = f.t.repo.path.parent().unwrap().join("someone-elses-index");
        let result = run(
            f.t.repo
                .curate_command(&["fixup", &f.target])
                .env("GIT_INDEX_FILE", &stranger),
            None,
        );
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(
            f.t.repo.file_at(&format!("{}~1", f.clean), "a.txt"),
            "A\nA more\n"
        );
    }

    /// No checkout, no stash. That's the whole point of doing it in the object database.
    #[test]
    fn never_touches_the_working_tree() {
        let f = set_up();
        let before = f.t.repo.mtimes();
        f.t.repo.git(&["add", "a.txt"]);
        f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(f.t.repo.mtimes(), before);
    }

    #[test]
    fn preserves_authorship_of_replayed_commits() {
        let f = set_up();
        let authors_before = f.t.repo.git(&["log", "--format=%an <%ae> %aI", &f.clean]);
        f.t.repo.git(&["add", "a.txt"]);
        f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(
            f.t.repo.git(&["log", "--format=%an <%ae> %aI", &f.clean]),
            authors_before
        );
    }

    #[test]
    fn amending_the_tip_needs_no_replay() {
        let f = set_up();
        f.t.repo.git(&["add", "a.txt"]);
        let tip = f.t.repo.git(&["rev-parse", &f.clean]);
        assert_eq!(f.t.repo.curate(&["fixup", &tip]).code, 0);
        assert_eq!(f.t.repo.log(&f.clean).len(), 3);
    }

    #[test]
    fn refuses_a_target_that_is_not_on_the_clean_line() {
        let f = set_up();
        f.t.repo.git(&["add", "a.txt"]);
        let working = f.t.repo.status_fields()["working"].clone();
        let stranger = f.t.repo.git(&["rev-parse", &working]);
        assert_eq!(f.t.repo.curate(&["fixup", &stranger]).code, 1);
    }

    #[test]
    fn refuses_a_target_that_does_not_resolve() {
        let f = set_up();
        f.t.repo.git(&["add", "a.txt"]);
        let before = f.t.repo.git(&["for-each-ref"]);
        let result = f.t.repo.curate(&["fixup", "no-such-commit"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("cannot resolve no-such-commit"),
            "{}",
            result.stderr
        );
        assert_eq!(f.t.repo.git(&["for-each-ref"]), before);
    }

    #[test]
    fn continue_and_abort_with_nothing_paused_are_refused() {
        let f = set_up();
        for flag in ["--continue", "--abort"] {
            let result = f.t.repo.curate(&["fixup", flag]);
            assert_eq!(result.code, 1, "{flag}");
            assert!(
                result.stderr.contains("no fixup in progress"),
                "{flag}: {}",
                result.stderr
            );
        }
    }

    #[test]
    fn resolve_with_nothing_paused_is_refused() {
        let f = set_up();
        let result = f.t.repo.curate(&["resolve"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("no conflict to resolve"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn refuses_when_nothing_is_approved_to_fix_up() {
        let f = set_up();
        let result = f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(result.code, 1);
        let said = format!("{}{}", result.stdout, result.stderr).to_lowercase();
        assert!(said.contains("nothing"), "{said}");
    }

    #[test]
    fn refuses_outside_review_mode() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        assert_eq!(f.t.repo.curate(&["fixup", &f.target]).code, 1);
    }

    #[test]
    fn handles_a_root_commit_as_the_target() {
        let f = set_up();
        f.t.repo.git(&["add", "a.txt"]);
        let root = f.t.repo.git(&["rev-list", "--max-parents=0", &f.clean]);
        let result = f.t.repo.curate(&["fixup", &root]);
        assert!([0, 2].contains(&result.code), "{}", result.stderr);
        assert_eq!(
            f.t.repo
                .git(&["rev-list", "--count", "--max-parents=0", &f.clean]),
            "1"
        );
    }
}

/// Folding into an old commit conflicts when a later one touched the same lines.
///
/// That also means it will conflict again on replay, so two resolutions, not one. That's
/// inherent, and the tool should say so rather than be surprised.
mod fixup_conflicts {
    use super::harness::Case;
    use std::collections::BTreeSet;
    use std::fs;

    struct Fixture {
        t: Case,
        base: String,
        clean: String,
        target: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        t.repo.write("f.txt", "one\n");
        let base = t.repo.commit_all("base");
        t.repo.write("f.txt", "four\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.stage_hunk("f.txt", "four\n", "two\n");
        t.repo.git(&["commit", "-q", "-m", "A"]);
        t.repo.stage_hunk("f.txt", "four\n", "three\n");
        t.repo.git(&["commit", "-q", "-m", "B"]);
        let clean = t.repo.status_fields()["clean"].clone();
        let target = t.repo.git(&["rev-parse", &format!("{clean}~1")]);
        t.repo.git(&["add", "f.txt"]);
        t.repo.use_merge_tool(None);
        Fixture {
            t,
            base,
            clean,
            target,
        }
    }

    #[test]
    fn reports_a_conflict_without_moving_anything() {
        let f = set_up();
        let before = f.t.repo.git(&["for-each-ref"]);
        let tree_before = f.t.repo.mtimes();
        let result = f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(result.code, 2);
        assert!(format!("{}{}", result.stdout, result.stderr).contains("f.txt"));
        assert_eq!(
            f.t.repo.git(&["for-each-ref"]),
            before,
            "a ref moved on conflict"
        );
        assert_eq!(
            f.t.repo.mtimes(),
            tree_before,
            "the working tree was touched"
        );
    }

    #[test]
    fn warns_that_a_later_commit_will_conflict_too() {
        let f = set_up();
        let result = f.t.repo.curate(&["fixup", &f.target]);
        assert!(
            format!("{}{}", result.stdout, result.stderr).contains('B'),
            "should name the later commit that also changes f.txt"
        );
    }

    #[test]
    fn status_says_a_fixup_is_pending() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(f.t.repo.status_fields()["fixup"], "pending");
    }

    #[test]
    fn resolve_offers_all_three_stages() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        f.t.repo.curate(&["resolve"]);
        let names = super::names_starting(&f.t.repo.path.join(".git/curate"), "f.txt.");
        let want: BTreeSet<String> = ["f.txt.BASE", "f.txt.LOCAL", "f.txt.REMOTE"]
            .map(String::from)
            .into();
        assert_eq!(names, want);
    }

    #[test]
    fn resolve_says_what_to_run_next() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        let out = f.t.repo.curate(&["resolve"]).stdout;
        assert!(out.contains("resolve: 1 of 1 resolved\n"), "{out}");
        assert!(out.contains("then:    curate fixup --continue"), "{out}");
    }

    #[test]
    fn abort_leaves_every_ref_exactly_where_it_was() {
        let f = set_up();
        let before = f.t.repo.git(&["for-each-ref"]);
        f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(f.t.repo.curate(&["fixup", "--abort"]).code, 0);
        assert_eq!(f.t.repo.git(&["for-each-ref"]), before);
        assert_eq!(f.t.repo.status_fields()["fixup"], "none");
    }

    /// A repository mid-rebase is unusable. This one is not.
    #[test]
    fn you_can_keep_working_while_a_fixup_is_paused() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        assert_eq!(f.t.repo.curate(&["write"]).code, 0);
        f.t.repo.write("g.txt", "more work\n");
        f.t.repo.commit_all("carried on");
        f.t.repo.curate(&["read"]);
        assert_eq!(f.t.repo.status_fields()["fixup"], "pending");
    }

    #[test]
    fn continue_finishes_after_both_resolutions() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        for _ in 0..2 {
            if f.t.repo.status_fields()["fixup"] != "pending" {
                break;
            }
            f.t.repo.curate(&["resolve"]);
            f.t.repo.curate(&["fixup", "--continue"]);
        }
        assert_eq!(f.t.repo.status_fields()["fixup"], "none");
        assert_eq!(f.t.repo.log(&f.clean), ["B", "A", "base"]);
        for commit in [format!("{}~1", f.clean), f.clean.clone()] {
            assert!(!f.t.repo.file_at(&commit, "f.txt").contains("<<<<<<<"));
        }
    }

    /// The clean line is the one branch that exists to have no markers in it.
    ///
    /// Nothing resolved and `--continue` anyway used to rebuild the commit around merge-tree's
    /// marked-up tree and report success, which put markers on the clean line, nested ones by
    /// the second step.
    #[test]
    fn continue_refuses_while_a_conflict_is_unresolved() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        let before = f.t.repo.git(&["for-each-ref"]);
        let result = f.t.repo.curate(&["fixup", "--continue"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("f.txt"), "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["for-each-ref"]), before);
        assert_eq!(f.t.repo.status_fields()["fixup"], "pending");
    }

    /// Resolving is about what the file says, not about whether it changed.
    #[test]
    fn nor_when_the_merge_tool_left_the_markers_in() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        f.t.repo
            .use_merge_tool(Some("printf \"x\n\" >> \"$MERGED\""));
        f.t.repo.curate(&["resolve"]);
        assert_eq!(f.t.repo.curate(&["fixup", "--continue"]).code, 1);
    }

    /// No merge tool is the common case at a terminal, and it has to work.
    ///
    /// `resolve` writes the marked-up file and says where. Editing it there is the resolution,
    /// and nothing else has to be run to say so.
    #[test]
    fn a_hand_edited_stage_file_is_a_resolution() {
        let f = set_up();
        f.t.repo.git(&["config", "--unset", "merge.tool"]);
        f.t.repo.curate(&["fixup", &f.target]);
        f.t.repo.curate(&["resolve"]);
        fs::write(f.t.repo.stage_file("f.txt"), "by hand\n").unwrap();
        assert_eq!(f.t.repo.curate(&["fixup", "--continue"]).code, 2);
        fs::write(f.t.repo.stage_file("f.txt"), "by hand\n").unwrap(); // again, on replay
        assert_eq!(f.t.repo.curate(&["fixup", "--continue"]).code, 0);
        assert_eq!(
            f.t.repo.file_at(&format!("{}~1", f.clean), "f.txt"),
            "by hand\n"
        );
    }

    /// Deleting the marked-up file is a resolution, and the file goes.
    #[test]
    fn deleting_the_stage_file_resolves_by_deleting_the_file() {
        let f = set_up();
        f.t.repo.git(&["config", "--unset", "merge.tool"]);
        f.t.repo.curate(&["fixup", &f.target]);
        for code in [2, 0] {
            // the fold, then the replay
            f.t.repo.curate(&["resolve"]);
            fs::remove_file(f.t.repo.stage_file("f.txt")).unwrap();
            assert_eq!(f.t.repo.curate(&["fixup", "--continue"]).code, code);
        }
        assert_eq!(f.t.repo.log(&f.clean), ["B", "A", "base"]);
        assert_eq!(
            f.t.repo
                .git(&["ls-tree", "--name-only", &format!("{}~1", f.clean)]),
            ""
        );
    }

    /// Another fixup, a new base, a transfer, an integrate. Each would leave the paused one
    /// folding into commits that are no longer there.
    #[test]
    fn a_paused_fixup_holds_off_whatever_would_move_the_clean_line() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        let before = f.t.repo.git(&["for-each-ref"]);
        let cases: [(&[&str], &str); 4] = [
            (&["fixup", &f.target], "already paused"),
            (&["update-base", &f.base], "paused on a conflict"),
            (&["transfer", "wip"], "paused on a conflict"),
            (&["integrate", "--into", "main"], "paused on a conflict"),
        ];
        for (args, says) in cases {
            let result = f.t.repo.curate(args);
            assert_eq!(result.code, 1, "{}: {}", args[0], result.stdout);
            assert!(
                result.stderr.contains(says),
                "{}: {}",
                args[0],
                result.stderr
            );
        }
        assert_eq!(f.t.repo.git(&["for-each-ref"]), before);
    }

    #[test]
    fn status_says_how_to_go_on() {
        let f = set_up();
        f.t.repo.curate(&["fixup", &f.target]);
        let said = f.t.repo.curate(&["status"]).stdout;
        assert!(
            said.contains("paused on a conflict -- `curate resolve`"),
            "{said}"
        );
    }

    /// Only a file with both ends of a conflict in it is still conflicted.
    #[test]
    fn a_resolution_may_quote_one_kind_of_marker() {
        let f = set_up();
        f.t.repo.git(&["config", "--unset", "merge.tool"]);
        f.t.repo.curate(&["fixup", &f.target]);
        for code in [2, 0] {
            f.t.repo.curate(&["resolve"]);
            fs::write(f.t.repo.stage_file("f.txt"), ">>>>>>> quoted\n").unwrap();
            assert_eq!(f.t.repo.curate(&["fixup", "--continue"]).code, code);
        }
    }

    /// The resolution is a tree nobody staged, so both have to catch up.
    #[test]
    fn after_a_resolution_the_index_and_the_record_are_the_clean_tip() {
        let f = set_up();
        f.t.repo.git(&["config", "--unset", "merge.tool"]);
        f.t.repo.curate(&["fixup", &f.target]);
        for _ in 0..2 {
            f.t.repo.curate(&["resolve"]);
            fs::write(f.t.repo.stage_file("f.txt"), "by hand\n").unwrap();
            f.t.repo.curate(&["fixup", "--continue"]);
        }
        let tip = f.t.repo.tree_of(&f.clean);
        // The record first. write-tree updates the index's cache, which fires the hook that
        // records it, and would hide a fixup that did not.
        let reference =
            f.t.repo
                .git(&["for-each-ref", "--format=%(refname)", "refs/curate"]);
        assert_eq!(f.t.repo.tree_of(&reference), tip);
        assert_eq!(f.t.repo.index_tree(None), tip);
    }

    #[test]
    fn resolve_with_no_merge_tool_says_where_to_edit() {
        let f = set_up();
        f.t.repo.git(&["config", "--unset", "merge.tool"]);
        f.t.repo.curate(&["fixup", &f.target]);
        let result = f.t.repo.curate(&["resolve"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(
            result.stdout.contains("no merge tool configured"),
            "{}",
            result.stdout
        );
    }

    /// The stage files are where a resolution lives. There is nowhere else.
    #[test]
    fn resolve_does_not_clobber_a_hand_edit() {
        let f = set_up();
        f.t.repo.git(&["config", "--unset", "merge.tool"]);
        f.t.repo.curate(&["fixup", &f.target]);
        f.t.repo.curate(&["resolve"]);
        fs::write(f.t.repo.stage_file("f.txt"), "by hand\n").unwrap();
        f.t.repo.curate(&["resolve"]);
        assert_eq!(
            fs::read_to_string(f.t.repo.stage_file("f.txt")).unwrap(),
            "by hand\n"
        );
    }
}

/// Two reviews, both paused on a fixup conflict, neither in the other's way.
mod two_at_once {
    use super::harness::Case;

    /// Leave `branch` with a review whose fixup is stuck on a conflict.
    fn paused_fixup_on(t: &Case, branch: &str, base: &str) -> String {
        t.repo.git(&["switch", "-q", "-c", branch, base]);
        t.repo.write("f.txt", &format!("{branch} four\n"));
        t.repo.commit_all(&format!("{branch} work"));
        assert_eq!(t.repo.curate(&["start", "--from", base]).code, 0);
        t.repo.curate(&["read"]);
        t.repo.stage_hunk("f.txt", "", &format!("{branch} two\n"));
        t.repo.git(&["commit", "-q", "-m", &format!("{branch} A")]);
        t.repo.stage_hunk("f.txt", "", &format!("{branch} three\n"));
        t.repo.git(&["commit", "-q", "-m", &format!("{branch} B")]);
        let clean = t.repo.status_fields()["clean"].clone();
        t.repo.use_merge_tool(None);
        t.repo.git(&["add", "f.txt"]);
        let target = t.repo.git(&["rev-parse", &format!("{clean}~1")]);
        assert_eq!(t.repo.curate(&["fixup", &target]).code, 2);
        clean
    }

    #[test]
    fn each_review_keeps_its_own_paused_fixup() {
        let t = Case::new();
        let base = t.make_base();
        let first = paused_fixup_on(&t, "one", &base);
        t.repo.curate(&["write"]);

        let second = paused_fixup_on(&t, "two", &base);
        assert_eq!(t.repo.status_fields()["fixup"], "pending");
        t.repo.curate(&["write"]);

        // Back to the first, which is exactly where it was left.
        t.repo.git(&["switch", "-q", "one"]);
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.status_fields()["fixup"], "pending");
        assert_eq!(t.repo.status_fields()["clean"], first);

        // And finishing one does not disturb the other.
        for _ in 0..3 {
            if t.repo.status_fields()["fixup"] != "pending" {
                break;
            }
            t.repo.curate(&["resolve"]);
            t.repo.curate(&["fixup", "--continue"]);
        }
        assert_eq!(t.repo.status_fields()["fixup"], "none");
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "two"]);
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.status_fields()["clean"], second);
        assert_eq!(t.repo.status_fields()["fixup"], "pending");
    }
}

/// What `resolve` hands a merge tool is the file, exactly.
///
/// It used to come through `git()`, whose output is stripped, so the first line lost its
/// indentation and trailing blank lines went away. Then whatever the tool produced from that was
/// hashed straight onto the clean line. Content is bytes the whole way.
mod bytes {
    use super::harness::Case;
    use std::fs;

    const CONTENT: &str = "    def f():\n        return 1\n\n\n";

    fn content(digit: &str) -> String {
        CONTENT.replace('1', digit)
    }

    fn set_up() -> (Case, String, String) {
        let t = Case::new();
        t.repo.write("f.txt", CONTENT);
        let base = t.repo.commit_all("base");
        t.repo.write("f.txt", &content("4"));
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.stage_hunk("f.txt", "", &content("2"));
        t.repo.git(&["commit", "-q", "-m", "A"]);
        t.repo.stage_hunk("f.txt", "", &content("3"));
        t.repo.git(&["commit", "-q", "-m", "B"]);
        let clean = t.repo.status_fields()["clean"].clone();
        let target = t.repo.git(&["rev-parse", &format!("{clean}~1")]);
        t.repo.git(&["add", "f.txt"]);
        (t, clean, target)
    }

    #[test]
    fn the_sides_are_the_blobs_verbatim() {
        let (t, _, target) = set_up();
        t.repo.curate(&["fixup", &target]);
        let local = t.repo.stage_file("f.txt").with_file_name("f.txt.LOCAL");
        assert_eq!(fs::read_to_string(local).unwrap(), content("2"));
    }

    #[test]
    fn a_resolution_lands_byte_for_byte() {
        let (t, clean, target) = set_up();
        t.repo.use_merge_tool(None); // takes LOCAL wholesale
        t.repo.curate(&["fixup", &target]);
        for _ in 0..2 {
            if t.repo.status_fields()["fixup"] != "pending" {
                break;
            }
            t.repo.curate(&["resolve"]);
            t.repo.curate(&["fixup", "--continue"]);
        }
        assert_eq!(t.repo.status_fields()["fixup"], "none");
        assert_eq!(t.repo.file_at(&format!("{clean}~1"), "f.txt"), content("2"));
    }
}

/// merge-tree writes one side for a binary conflict and calls it a conflict.
///
/// There are no markers to remove, so `--continue`'s usual test says nothing. Leaving the file
/// alone is not a resolution there, since it's walking away with a side picked for you. So the
/// test becomes whether you changed it at all.
mod binary_conflict {
    use super::harness::Case;
    use std::fs;

    fn set_up() -> (Case, String, String) {
        let t = Case::new();
        fs::write(t.repo.path.join("f.bin"), b"base\0\n").unwrap();
        let base = t.repo.commit_all("base");
        fs::write(t.repo.path.join("f.bin"), b"final\0\n").unwrap();
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        for name in ["A", "B"] {
            let info = format!("100644,{},f.bin", t.repo.blob(&format!("{name}\0")));
            t.repo.git(&["update-index", "--add", "--cacheinfo", &info]);
            t.repo.git(&["commit", "-q", "-m", name]);
        }
        let clean = t.repo.status_fields()["clean"].clone();
        let target = t.repo.git(&["rev-parse", &format!("{clean}~1")]);
        t.repo.git(&["add", "f.bin"]);
        (t, clean, target)
    }

    #[test]
    fn the_side_is_written_as_bytes() {
        let (t, _, target) = set_up();
        t.repo.curate(&["fixup", &target]);
        let given = fs::read(t.repo.stage_file("f.bin")).unwrap();
        assert!(
            !given.windows(7).any(|w| w == b"<<<<<<<"),
            "merge-tree cannot mark up a binary"
        );
        assert!(given.contains(&0), "and a decode would have corrupted it");
    }

    #[test]
    fn leaving_it_untouched_is_not_a_resolution() {
        let (t, _, target) = set_up();
        t.repo.curate(&["fixup", &target]);
        let before = t.repo.git(&["for-each-ref"]);
        let result = t.repo.curate(&["fixup", "--continue"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("f.bin"), "{}", result.stderr);
        assert_eq!(t.repo.git(&["for-each-ref"]), before);
    }

    #[test]
    fn changing_it_is() {
        let (t, clean, target) = set_up();
        t.repo.curate(&["fixup", &target]);
        for _ in 0..2 {
            if t.repo.status_fields()["fixup"] != "pending" {
                break;
            }
            fs::write(t.repo.stage_file("f.bin"), b"chosen\0\n").unwrap();
            t.repo.curate(&["fixup", "--continue"]);
        }
        assert_eq!(t.repo.status_fields()["fixup"], "none");
        assert_eq!(
            t.repo
                .git_raw(&["cat-file", "blob", &format!("{clean}~1:f.bin")]),
            "chosen\0\n"
        );
    }
}
