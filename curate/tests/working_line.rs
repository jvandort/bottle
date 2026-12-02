//! The working line moving underneath a review.

mod harness;

mod working_line_moves {
    use super::harness::Case;

    fn set_up() -> (Case, String) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        (t, approved)
    }

    #[test]
    fn approvals_survive_a_commit_on_the_working_line() {
        let (t, approved) = set_up();
        t.repo.curate(&["write"]);
        t.repo.write("g.txt", "new\n");
        t.repo.commit_all("more");
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.index_tree(None), approved);
        assert_eq!(t.repo.short_status(), ["M  f.txt", "?? g.txt"]);
    }

    /// Content-based approval is why rebasing and squashing cost nothing.
    #[test]
    fn approvals_survive_a_rewritten_history() {
        let (t, approved) = set_up();
        t.repo.curate(&["write"]);
        t.repo
            .git(&["commit", "-q", "--amend", "-m", "their work, reworded"]);
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.index_tree(None), approved);
        assert_eq!(t.repo.short_status(), ["M  f.txt"]);
    }

    #[test]
    fn a_re_touched_file_comes_back_unapproved() {
        let (t, _) = set_up();
        t.repo.curate(&["write"]);
        t.repo.write("f.txt", "ONE\nTWO\nthree\n");
        t.repo.commit_all("changed it again");
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.short_status(), ["MM f.txt"]);
        assert!(
            !t.repo.git(&["diff"]).contains("+ONE"),
            "the approved line reappeared"
        );
    }

    #[test]
    fn only_the_working_line_and_the_tree_move() {
        let (t, _) = set_up();
        let clean = t.repo.status_fields()["clean"].clone();
        let clean_before = t.repo.git(&["rev-parse", &clean]);
        t.repo.curate(&["write"]);
        t.repo.write("g.txt", "new\n");
        t.repo.commit_all("more");
        t.repo.curate(&["read"]);
        let clean = t.repo.status_fields()["clean"].clone();
        assert_eq!(t.repo.git(&["rev-parse", &clean]), clean_before);
    }
}
