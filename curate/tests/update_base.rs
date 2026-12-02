//! `curate update-base`: a working line rebased in place, and its review moved onto the new
//! base with it.

mod harness;

/// feature reviewed, part committed to the clean line and part approved, then rebased onto a
/// main that moved on.
mod update_base {
    use super::harness::Case;
    use std::fs;
    use std::path::Path;

    struct Fixture {
        t: Case,
        base: String,
        main: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        t.repo.write("a.txt", "a1\na2\na3\n");
        t.repo.write("g.txt", "g\n");
        let base = t.repo.commit_all("base");
        t.repo.git(&["branch", "main"]);
        t.repo.git(&["switch", "-q", "-c", "feature"]);
        t.repo.write("a.txt", "A1\na2\na3\n");
        t.repo.write("b.txt", "B\n");
        t.repo.commit_all("work on feature");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "a.txt"]);
        t.repo.git(&["commit", "-q", "-m", "Change a"]);
        t.repo.git(&["add", "b.txt"]); // approved, not committed
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "main"]);
        t.repo.write("g.txt", "G upstream\n");
        let main = t.repo.commit_all("upstream");
        t.repo.git(&["switch", "-q", "feature"]);
        t.repo.git(&["rebase", "-q", "main"]);
        Fixture { t, base, main }
    }

    impl Fixture {
        fn update_base(&self, args: &[&str]) -> String {
            let mut all = vec!["update-base"];
            all.extend(args);
            let result = self.t.repo.curate(&all);
            assert_eq!(result.code, 0, "{}", result.stderr);
            result.stdout
        }
    }

    #[test]
    fn what_upstream_did_is_not_left_to_review() {
        let f = set_up();
        f.t.repo.curate(&["read"]);
        // The reason for this.
        assert!(f.t.repo.short_status().contains(&" M g.txt".to_string()));
        f.update_base(&["main"]);
        assert_eq!(f.t.repo.short_status(), ["A  b.txt"]);
        assert_eq!(
            f.t.repo.log("curate/feature"),
            ["Change a", "upstream", "base"]
        );
        assert_eq!(f.t.repo.status_fields()["base"], f.main);
    }

    #[test]
    fn the_approvals_it_carried_are_recorded_not_only_cached() {
        let f = set_up();
        f.update_base(&["main"]);
        remove_caches(&f.t.repo.path.join(".git/curate"));
        f.t.repo.curate(&["read"]);
        assert_eq!(f.t.repo.short_status(), ["A  b.txt"]);
    }

    /// Every file named `index.*` under `dir`, removed.
    fn remove_caches(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                remove_caches(&entry.path());
            } else if entry.file_name().to_string_lossy().starts_with("index.") {
                fs::remove_file(entry.path()).unwrap();
            }
        }
    }

    #[test]
    fn it_comes_back_in_the_mode_it_left() {
        let f = set_up();
        f.update_base(&["main"]);
        assert_eq!(f.t.repo.status_fields()["mode"], "write");
        f.t.repo.curate(&["read"]);
        f.t.repo.curate(&["update-base", &f.base]);
        assert_eq!(f.t.repo.status_fields()["mode"], "read");
    }

    #[test]
    fn and_the_review_can_be_integrated() {
        let f = set_up();
        f.update_base(&["main"]);
        f.t.repo.curate(&["read"]);
        f.t.repo.git(&["commit", "-q", "-m", "Add b"]);
        let result = f.t.repo.curate(&["integrate", "--into", "shipped"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(
            f.t.repo.log("shipped"),
            ["Add b", "Change a", "upstream", "base"]
        );
    }

    #[test]
    fn it_says_how_to_go_back() {
        let f = set_up();
        let out = f.update_base(&["main"]);
        let back = format!("`curate update-base {}` goes back", &f.base[..8]);
        assert!(out.contains(&back), "{out}");
        assert!(out.contains("1 clean commit(s) replayed"), "{out}");
    }

    #[test]
    fn the_same_base_changes_nothing() {
        let f = set_up();
        let refs = ["for-each-ref", "refs/heads", "refs/curate"];
        let before = f.t.repo.git(&refs);
        assert!(f.update_base(&[&f.base]).contains("nothing to change"));
        assert_eq!(f.t.repo.git(&refs), before);
    }

    #[test]
    fn on_a_terminal_enter_takes_where_it_was_rebased_onto() {
        let f = set_up();
        let out = f.t.on_a_terminal(&["update-base"], &["\r"]);
        assert!(out.contains("current base"), "{out}");
        assert_eq!(f.t.repo.status_fields()["base"], f.main);
    }

    #[test]
    fn off_a_terminal_the_base_has_to_be_named() {
        let f = set_up();
        let result = f.t.repo.curate(&["update-base"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("curate update-base <base>"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn with_no_review_there_is_nothing_to_move() {
        let f = set_up();
        f.t.repo.git(&["switch", "-q", "main"]);
        let result = f.t.repo.curate(&["update-base", "main"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("no review here"),
            "{}",
            result.stderr
        );
    }
}
