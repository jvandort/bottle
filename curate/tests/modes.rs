//! Switching between the two lines, and what each shows.

mod harness;

use std::fs;
use std::path::Path;

/// Every file named `name` under `dir`.
fn all_named(dir: &Path, name: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            found.extend(all_named(&entry.path(), name));
        } else if entry.file_name() == name {
            found.push(entry.path());
        }
    }
    found
}

mod mode_switch {
    use super::all_named;
    use super::harness::Case;
    use std::fs;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.write("junk.txt", "debug\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    #[test]
    fn review_mode_points_head_at_the_clean_line() {
        let t = set_up();
        t.repo.curate(&["read"]);
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "read");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), fields["clean"]);
    }

    /// `curate read` renamed the mode, not the state. A curate from before reads it as its own.
    #[test]
    fn read_mode_is_stored_as_every_curate_knows_it() {
        let t = set_up();
        t.repo.curate(&["read"]);
        let state = t.repo.path.join(".git/curate");
        assert_eq!(
            fs::read_to_string(state.join("mode")).unwrap().trim(),
            "review"
        );
        assert_eq!(
            fs::read_to_string(state.join("version")).unwrap().trim(),
            "1"
        );
        assert_eq!(t.repo.status_fields()["mode"], "read");
    }

    /// The property the whole design rests on. No files move, so no reindex.
    #[test]
    fn switching_does_not_touch_a_single_file() {
        let t = set_up();
        let before = t.repo.mtimes();
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.mtimes(), before);
        t.repo.curate(&["write"]);
        assert_eq!(t.repo.mtimes(), before);
    }

    /// The case that prompted it. In read mode, with anything left unread, rebuilding
    /// index.write fell back to a bare read-tree, and the refresh after it hashed every file,
    /// 6s in a big repository. A fetch that moves the working line's upstream is what drops
    /// index.write.
    #[test]
    fn a_lost_write_index_rebuilds_keeping_the_stat_cache() {
        let t = set_up();
        t.repo.curate(&["read"]);
        for parked in all_named(&t.repo.path.join(".git/curate"), "index.write") {
            fs::remove_file(parked).unwrap();
        }
        assert_eq!(t.repo.curate(&["write"]).code, 0);
        let log = fs::read_to_string(t.repo.path.join(".git/curate/log")).unwrap();
        assert!(log.contains("note: rebuilding index.write"), "{log}");
        assert!(!log.contains("failed"), "{log}");
        assert_eq!(sorted(t.repo.short_status()), Vec::<String>::new());
    }

    #[test]
    fn unstaged_in_review_mode_is_the_review_to_do_list() {
        let t = set_up();
        t.repo.curate(&["read"]);
        assert_eq!(sorted(t.repo.short_status()), [" M f.txt", "?? junk.txt"]);
    }

    #[test]
    fn write_mode_hides_the_review_and_shows_only_your_own_edits() {
        let t = set_up();
        t.repo.curate(&["write"]);
        assert_eq!(t.repo.short_status(), Vec::<String>::new());
        t.repo.write("f.txt", "ONE\ntwo\nMY EDIT\n");
        assert_eq!(t.repo.short_status(), [" M f.txt"]);
    }

    /// Which matters when a line has gone missing and you are reading it.
    #[test]
    fn the_reflog_says_which_switch_was_which() {
        let t = set_up();
        t.repo.curate(&["read"]);
        t.repo.curate(&["write"]);
        let reflog = t.repo.git(&["reflog", "--format=%gs"]);
        assert!(reflog.contains("curate: read mode"), "{reflog}");
        assert!(reflog.contains("curate: write mode"), "{reflog}");
    }

    #[test]
    fn each_mode_keeps_its_own_staged_set() {
        let t = set_up();
        t.repo.curate(&["write"]);
        t.repo.write("mine.txt", "mine\n");
        t.repo.git(&["add", "mine.txt"]);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        t.repo.curate(&["write"]);
        assert!(
            t.repo.short_status().contains(&"A  mine.txt".to_string()),
            "write staging was clobbered"
        );
    }
}

/// `curate switch` toggles, so there is one key to bind.
mod switching {
    use super::harness::Case;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t
    }

    #[test]
    fn switch_toggles_both_ways() {
        let t = set_up();
        t.repo.curate(&["switch"]);
        assert_eq!(t.repo.status_fields()["mode"], "read");
        t.repo.curate(&["switch"]);
        assert_eq!(t.repo.status_fields()["mode"], "write");
    }

    /// It was a second name for `write`, and one name is enough.
    #[test]
    fn there_is_no_end_verb() {
        let t = set_up();
        assert_eq!(t.repo.curate(&["end"]).code, 1);
    }
}

/// A mode switch that cannot finish must leave nothing half-done.
///
/// Every failure but one leaves HEAD and the recorded mode disagreeing, which the invariant
/// catches loudly. A failure to move HEAD would not. Both would still say the old mode while the
/// live index had already become the new one's, which is consistent, and wrong.
mod switch_failure {
    use super::harness::Case;
    use std::fs;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        // g.txt is never approved, so the two index files differ. Without it the working line's
        // tree equals the approved one and this test cannot tell whether anything moved.
        t.repo.write("g.txt", "new\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t
    }

    /// An editor's git holding the index is the one thing a switch must not move under.
    #[test]
    fn a_held_index_lock_is_waited_out_rather_than_raced() {
        let t = set_up();
        let lock = t.repo.path.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let result = t.repo.curate(&["read"]);
        fs::remove_file(&lock).unwrap();
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("holds .git/index.lock"),
            "{}",
            result.stderr
        );
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
        assert_eq!(t.repo.curate(&["read"]).code, 0);
    }

    #[test]
    fn a_line_deleted_by_hand_is_not_switched_to() {
        let t = set_up();
        t.repo.git(&["branch", "-D", "curate/wip"]);
        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("'curate/wip' does not exist"),
            "{}",
            result.stderr
        );
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
    }

    #[test]
    fn a_failed_switch_leaves_the_indexes_where_they_were() {
        let t = set_up();
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["write"]);
        let live = t.repo.index_tree(None);

        // Make the ref move fail, and only that. Holding HEAD.lock stops symbolic-ref without
        // stopping anything before it.
        let lock = t.repo.path.join(".git/HEAD.lock");
        fs::write(&lock, "").unwrap();
        let result = t.repo.curate(&["read"]);
        fs::remove_file(&lock).unwrap();

        assert_eq!(result.code, 1);
        assert_eq!(t.repo.index_tree(None), live, "the live index moved");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
        assert_eq!(t.repo.status_fields()["mode"], "write");

        t.repo.curate(&["read"]);
        assert_eq!(t.repo.index_tree(None), approved, "approvals were lost");
    }
}
