//! Asking, when there is a terminal to ask at.
//!
//! The picker's keys are unit tests in src/pick.rs.

mod harness;

/// On a terminal the tool asks for the base. Anywhere else it takes a flag.
mod prompting {
    use super::harness::Case;

    fn set_up() -> (Case, String) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        (t, base)
    }

    #[test]
    fn switching_to_review_mode_with_no_review_asks_and_starts_one() {
        let (t, base) = set_up();
        let out = t.on_a_terminal(&["read"], &["\r", "/", &base, "\r"]);
        assert!(out.contains("Clean line for 'wip' starts at"), "{out}");
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "read");
        assert_eq!(t.repo.git(&["rev-parse", &fields["clean"]]), base);
    }

    /// What you want to recognise is "main", not what was last done to it.
    #[test]
    fn a_suggestion_names_the_branch_not_the_commit_message() {
        let (t, base) = set_up();
        t.repo.git(&["branch", "main", &base]); // something to fork from
        let out = t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert!(out.contains("Suggested: 'main'"), "{out}");
        assert_eq!(t.repo.git(&["rev-parse", "curate/wip"]), base);
    }

    /// The merge base is no longer main's tip, so saying "main" would lie.
    #[test]
    fn a_branch_that_has_moved_on_is_not_called_by_its_name() {
        let (t, base) = set_up();
        t.repo.git(&["branch", "main", &base]);
        let tree = t.repo.tree_of(&base);
        let moved = t
            .repo
            .git(&["commit-tree", &tree, "-p", &base, "-m", "someone else"]);
        t.repo.git(&["update-ref", "refs/heads/main", &moved]);
        let out = t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert!(out.contains("where 'wip' left 'main'"), "{out}");
        assert!(out.contains("1 commit since"), "{out}");
        assert_eq!(t.repo.git(&["rev-parse", "curate/wip"]), base);
    }

    /// origin/main is tried first, but main is ahead of it and the branch is on main, so main's
    /// merge base is the nearer one and the better guess.
    #[test]
    fn a_main_ahead_of_origin_main_is_the_guess() {
        let t = Case::new();
        let base = t.make_base();
        t.repo
            .git(&["update-ref", "refs/remotes/origin/main", &base]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        let mine = t.repo.commit_all("on main, not pushed");
        t.repo.git(&["branch", "main", &mine]);
        t.repo.write("f.txt", "ONE\nTWO\nthree\n");
        t.repo.commit_all("their work");
        let out = t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert!(out.contains("Suggested: 'main'"), "{out}");
        assert_eq!(t.repo.git(&["rev-parse", "curate/wip"]), mine);
    }

    /// Not on the first-parent line, so it goes at the end of the list, with its own subject,
    /// not the last one the list happened to read.
    #[test]
    fn a_guess_reached_only_through_a_merge_is_listed_as_itself() {
        let (t, base) = set_up();
        t.repo.git(&["branch", "main", &base]);
        let tree = t.repo.tree_of("wip");
        let side = t.repo.git(&["commit-tree", &tree, "-m", "side"]);
        let merge = t.repo.git(&[
            "commit-tree",
            &tree,
            "-p",
            &side,
            "-p",
            &base,
            "-m",
            "merge main",
        ]);
        t.repo.git(&["update-ref", "refs/heads/wip", &merge]);
        let out = t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert!(out.contains("best guess  base"), "{out}");
        assert_eq!(t.repo.git(&["rev-parse", "curate/wip"]), base);
    }

    #[test]
    fn an_answer_git_cannot_resolve_says_so_and_keeps_asking() {
        let (t, base) = set_up();
        let out = t.on_a_terminal(&["start"], &["\r", "/", "nonsense", "\r", "/", &base, "\r"]);
        assert!(out.contains("cannot resolve nonsense"), "{out}");
        assert_eq!(t.repo.git(&["rev-parse", "curate/wip"]), base);
    }

    #[test]
    fn a_clean_line_left_over_is_refused_before_asking() {
        let (t, base) = set_up();
        t.repo.git(&["branch", "curate/wip", &base]);
        let out = t.on_a_terminal(&["start"], &["\r"]); // wip, from the branches
        assert!(
            out.contains("curate/wip already exists, but no review has it"),
            "{out}"
        );
        assert!(!out.contains("Clean line for"), "{out}");
    }

    #[test]
    fn eof_cancels_and_creates_nothing() {
        let (t, _) = set_up();
        let out = t.on_a_terminal(&["read"], &["\x04"]);
        assert!(out.contains("cancelled"), "{out}");
        assert_eq!(t.repo.git(&["branch", "--list", "curate/wip"]), "");
        assert!(!t.repo.path.join(".git/curate/sessions").exists());
    }

    /// A pipe has nobody to answer, so the old refusal has to survive.
    #[test]
    fn off_a_terminal_it_refuses_rather_than_blocking() {
        let (t, _) = set_up();
        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("curate start"), "{}", result.stderr);
        assert_eq!(t.repo.git(&["branch", "--list", "curate/wip"]), "");
    }

    /// One way of asking, not a second one kept alive for dumb terminals.
    #[test]
    fn a_dumb_terminal_is_no_terminal_at_all() {
        let (t, _) = set_up();
        let out = t.on_a_terminal_with(&["read"], &[], "dumb", &[]);
        assert!(out.contains("curate start --from"), "{out}");
        assert_eq!(t.repo.git(&["branch", "--list", "curate/wip"]), "");
    }
}

/// The base as a list to move through, on a terminal that can show one.
mod picking {
    use super::harness::Case;

    struct Fixture {
        t: Case,
        base: String,
        first: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "main", &base]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        let first = t.repo.commit_all("their work");
        t.repo.write("f.txt", "ONE\nTWO\nthree\n");
        t.repo.commit_all("more of it");
        Fixture { t, base, first }
    }

    impl Fixture {
        fn clean(&self) -> String {
            self.t.repo.git(&["rev-parse", "curate/wip"])
        }
    }

    #[test]
    fn enter_takes_the_best_guess() {
        let f = set_up();
        let out = f.t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert!(out.contains("best guess"), "{out}");
        let starts = format!("Clean line starts at {} base", &f.base[..8]);
        assert!(out.contains(&starts), "{out}");
        assert_eq!(f.clean(), f.base);
    }

    /// Anything older is `/` and a revision. A list of everything is no help.
    #[test]
    fn the_list_stops_ten_commits_past_the_guess() {
        let f = set_up();
        let r = &f.t.repo;
        let tip = r.git(&["rev-parse", "wip"]);
        let base_tree = r.tree_of(&f.base);
        let mut older = r.git(&["commit-tree", &base_tree, "-m", "old 13"]);
        for n in (1..=12).rev() {
            let message = format!("old {n}");
            older = r.git(&["commit-tree", &base_tree, "-p", &older, "-m", &message]);
        }
        let main = r.git(&["commit-tree", &base_tree, "-p", &older, "-m", "base again"]);
        r.git(&["update-ref", "refs/heads/main", &main]);
        let tip_tree = r.tree_of(&tip);
        let wip = r.git(&["commit-tree", &tip_tree, "-p", "main", "-m", "their work"]);
        r.git(&["update-ref", "refs/heads/wip", &wip]);
        let out = f.t.on_a_terminal(&["start"], &["\r", "G", "q"]);
        assert!(out.contains("old 10"), "{out}");
        assert!(!out.contains("old 11"), "{out}");
    }

    #[test]
    fn the_list_names_the_branches_on_each_commit() {
        let f = set_up();
        let out = f.t.on_a_terminal(&["start"], &["q"]);
        assert!(out.contains("main"), "{out}");
        assert!(!out.contains("curate/"), "{out}");
    }

    #[test]
    fn k_moves_up_the_line() {
        let f = set_up();
        f.t.on_a_terminal(&["start"], &["\r", "k", "\r"]);
        assert_eq!(f.clean(), f.first);
    }

    /// Starting there would leave nothing to review. The top of the list is the commit below it.
    #[test]
    fn the_branch_tip_is_not_offered() {
        let f = set_up();
        let tip = f.t.repo.git(&["rev-parse", "wip"]);
        let out = f.t.on_a_terminal(&["start"], &["\r", "g", "\r"]);
        assert!(out.contains(&f.first[..8]), "{out}");
        assert!(!out.contains(&tip[..8]), "{out}");
        assert_eq!(f.clean(), f.first);
    }

    /// Its upstream is where it is, so there is no guess, and the tip is where a review that has
    /// nothing to read yet starts.
    #[test]
    fn unless_the_branch_has_nothing_of_its_own_yet() {
        let f = set_up();
        f.t.repo.git(&["update-ref", "refs/heads/main", "wip"]);
        f.t.on_a_terminal(&["start"], &["\r", "\r"]);
        assert_eq!(f.clean(), f.t.repo.git(&["rev-parse", "wip"]));
    }

    #[test]
    fn arrow_keys_move_too() {
        let f = set_up();
        // Up, as xterm sends it in keypad mode.
        f.t.on_a_terminal(&["start"], &["\r", "\x1bOA", "\r"]);
        assert_eq!(f.clean(), f.first);
    }

    #[test]
    fn slash_takes_any_revision() {
        let f = set_up();
        f.t.on_a_terminal(&["start"], &["\r", "/", "wip~1", "\r"]);
        assert_eq!(f.clean(), f.first);
    }

    #[test]
    fn q_cancels_and_creates_nothing() {
        let f = set_up();
        let out = f.t.on_a_terminal(&["read"], &["q"]);
        assert!(out.contains("cancelled"), "{out}");
        assert_eq!(f.t.repo.git(&["branch", "--list", "curate/wip"]), "");
        assert!(!f.t.repo.path.join(".git/curate/sessions").exists());
    }
}
