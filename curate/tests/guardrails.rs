//! What happens when HEAD moves out from under a review.

mod harness;

mod guardrails {
    use super::harness::Case;

    fn set_up() -> (Case, String) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["switch", "-q", "-c", "elsewhere", &base]);
        t.repo.write("f.txt", "ELSEWHERE\ntwo\nthree\n"); // or nothing is at risk
        t.repo.commit_all("elsewhere's own work");
        t.repo.git(&["switch", "-q", "wip"]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        (t, base)
    }

    fn approve_everything(t: &Case) {
        t.repo.git(&["add", "-A"]);
        t.repo.git(&["commit", "-q", "-m", "Everything"]);
    }

    /// Git's own protection, which exists only while something is unreviewed.
    #[test]
    fn an_unfinished_review_blocks_a_checkout_by_itself() {
        let (t, _) = set_up();
        let result = t.repo.git_ran(&["switch", "elsewhere"]);
        assert_ne!(result.code, 0);
    }

    #[test]
    fn a_finished_review_does_not_and_that_is_the_hazard() {
        let (t, _) = set_up();
        approve_everything(&t);
        let result = t.repo.git_ran(&["switch", "elsewhere"]);
        assert_eq!(result.code, 0, "git no longer protects us here");
    }

    /// Switching away is what you meant, so there is nothing to tell you.
    #[test]
    fn being_moved_out_of_review_mode_says_nothing() {
        let (t, _) = set_up();
        approve_everything(&t);
        let result = t.repo.git_ran(&["switch", "elsewhere"]);
        assert!(!result.stderr.contains("curate"), "{}", result.stderr);
    }

    /// The reported annoyance: forgetting `curate write` cost a round trip.
    #[test]
    fn and_stands_down_like_leaving_in_write_mode() {
        let (t, _) = set_up();
        approve_everything(&t);
        t.repo.git(&["switch", "-q", "elsewhere"]);
        let fields = t.repo.status_fields();
        assert_eq!(fields["consistent"], "yes");
        assert!(
            !fields.contains_key("clean"),
            "still claiming the review it left"
        );
        let result = t.repo.curate(&["read"]);
        assert!(
            !result.stderr.contains("moved it out from under"),
            "{}",
            result.stderr
        );
        assert!(
            result.stderr.contains("no review here"),
            "{}",
            result.stderr
        );
    }

    /// git switch between two reviews' working lines is how you move between them. No command
    /// was skipped, so there is nothing to report.
    #[test]
    fn switching_from_one_review_to_another_says_nothing() {
        let (t, base) = set_up();
        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "elsewhere"]);
        t.start(&base);
        t.repo.git(&["switch", "-q", "wip"]);
        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(result.stderr, "");
    }

    /// post-checkout stood the review down when git took HEAD away. Without that, the next
    /// `git add` on the clean line, with no curate command in between to notice, would be
    /// recorded over the approvals.
    #[test]
    fn back_onto_the_clean_line_by_git_an_add_is_not_an_approval() {
        let (t, _) = set_up();
        approve_everything(&t);
        let record = "refs/curate/curate%2Fwip";
        let approved = t.repo.git(&["rev-parse", &format!("{record}^{{tree}}")]);
        t.repo.git(&["switch", "-q", "elsewhere"]);
        t.repo.git(&["switch", "-q", "curate/wip"]);
        t.repo.write("g.txt", "not approved\n");
        t.repo.git(&["add", "g.txt"]);
        assert_eq!(
            t.repo.git(&["rev-parse", &format!("{record}^{{tree}}")]),
            approved
        );
    }

    /// The whole bug: the checkout is survivable, a blind mode switch is not.
    #[test]
    fn no_index_is_clobbered_after_being_moved() {
        let (t, _) = set_up();
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.git(&["commit", "-q", "-m", "Everything"]);
        t.repo.git(&["switch", "-q", "elsewhere"]);
        t.repo.curate(&["write"]);
        t.repo.curate(&["read"]);
        t.repo.git(&["switch", "-q", "wip"]);
        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(
            t.repo.index_tree(None),
            approved,
            "approvals were destroyed"
        );
    }

    /// post-index-change, so nothing is lost between invocations.
    #[test]
    fn approvals_are_recorded_as_they_are_made() {
        let (t, _) = set_up();
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        let fields = t.repo.status_fields();
        let clean = &fields["clean"]["refs/heads/".len()..];
        let slug = clean.replace('%', "%25").replace('/', "%2F");
        let recorded = t
            .repo
            .git_ran(&["rev-parse", &format!("refs/curate/{slug}^{{tree}}")])
            .stdout
            .trim()
            .to_string();
        assert_eq!(recorded, approved);
    }

    /// Every command records the approved set. Only a change may move the ref, or its reflog
    /// says something happened when nothing did.
    ///
    /// Later, by the clock. A commit made again in the same second is the same commit, and
    /// would hide a ref being rewritten.
    #[test]
    fn recording_what_is_already_recorded_moves_nothing() {
        let (t, _) = set_up();
        t.repo.git(&["add", "-A"]);
        let r#ref = t
            .repo
            .git(&["for-each-ref", "--format=%(refname)", "refs/curate"]);
        let before = t.repo.git(&["rev-parse", &r#ref]);
        let later = t
            .repo
            .curate_env(&["read"], &[("GIT_COMMITTER_DATE", "@4000000000 +0000")]);
        assert_eq!(later.code, 0, "{}", later.stderr);
        assert_eq!(t.repo.git(&["rev-parse", &r#ref]), before);
    }

    #[test]
    fn recovery_restores_the_last_recorded_approvals() {
        let (t, _) = set_up();
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        approve_everything(&t);
        t.repo.git(&["switch", "-q", "elsewhere"]);
        t.repo.git(&["switch", "-q", "wip"]);
        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        let now = t.repo.index_tree(None);
        assert!(
            now == approved || now == t.repo.tree_of("HEAD"),
            "{now} is neither"
        );
    }

    #[test]
    fn status_is_safe_to_run_in_a_broken_state() {
        let (t, _) = set_up();
        approve_everything(&t);
        t.repo.git(&["switch", "-q", "elsewhere"]);
        assert_eq!(t.repo.curate(&["status", "--porcelain"]).code, 0);
    }
}

/// `set_state` writes three files, and a crash can land between them.
///
/// Nothing makes that atomic, and nothing needs to. The recorded mode and HEAD are compared
/// before anything is touched, so a half-written state fails the comparison and is re-anchored
/// on HEAD rather than believed.
mod torn_write {
    use super::harness::Case;
    use std::fs;
    use std::path::PathBuf;

    fn set_up() -> (Case, String, PathBuf) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("work on wip");
        let state = t.repo.path.join(".git/curate");
        (t, base, state)
    }

    /// The torn write that start could leave: mode written, active not.
    #[test]
    fn an_active_pointer_left_behind_is_re_anchored() {
        let (t, base, state) = set_up();
        t.start(&base);
        let stale = fs::read_to_string(state.join("active")).unwrap();

        t.repo.curate(&["write"]);
        t.repo.git(&["switch", "-q", "-c", "second", &base]);
        t.repo.write("g.txt", "other\n");
        t.repo.commit_all("work on second");
        assert_eq!(t.repo.curate(&["start", "--from", &base]).code, 0);

        // As if the process died after writing `mode` and before `active`.
        fs::write(state.join("active"), stale).unwrap();

        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(
            t.repo.git(&["symbolic-ref", "HEAD"]),
            "refs/heads/curate/second"
        );
        assert_eq!(t.repo.status_fields()["consistent"], "yes");
    }

    /// And the other half: active written, mode not.
    #[test]
    fn a_mode_left_behind_is_re_anchored_too() {
        let (t, base, state) = set_up();
        t.start(&base);
        t.repo.curate(&["read"]);
        fs::write(state.join("mode"), "write\n").unwrap(); // HEAD still says review

        let result = t.repo.curate(&["write"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), "refs/heads/wip");
        assert_eq!(t.repo.status_fields()["consistent"], "yes");
    }
}
