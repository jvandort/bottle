//! `curate review <branch>`: pausing the review you are in to read another.

mod harness;

/// Two branches of work off one base, `wip` under review and read, `other` not yet.
mod review_another {
    use super::harness::{Case, sorted};
    use std::fs;

    pub struct Fixture {
        pub t: Case,
        pub base: String,
        pub other_tip: String,
    }

    pub fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "other"]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.write("wip.txt", "wip's\n");
        t.repo.commit_all("wip's work");
        t.repo.git(&["switch", "-q", "other"]);
        t.repo.write("g.txt", "other's\n");
        let other_tip = t.repo.commit_all("other's work");
        t.repo.git(&["switch", "-q", "wip"]);
        t.start(&base);
        assert_eq!(t.repo.curate(&["read"]).code, 0);
        t.repo.git(&["add", "wip.txt"]); // an approval, not yet committed
        Fixture { t, base, other_tip }
    }

    impl Fixture {
        pub fn review(&self, args: &[&str]) -> String {
            let mut all = vec!["review"];
            all.extend_from_slice(args);
            let result = self.t.repo.curate(&all).ok();
            result.stdout
        }

        fn refused(&self, args: &[&str]) -> String {
            let mut all = vec!["review"];
            all.extend_from_slice(args);
            let result = self.t.repo.curate(&all);
            assert_ne!(result.code, 0, "{}", result.stdout);
            result.stderr
        }

        fn r#where(&self) -> (String, String) {
            let fields = self.t.repo.status_fields();
            (fields["mode"].clone(), fields["working"].clone())
        }

        /// `genie/x` on each of two remotes, two threads' branches of one name, and the first
        /// already a branch here, tracking its remote's.
        pub fn two_remotes_with_genie_x(&self) {
            for remote in ["bottle/a", "bottle/b"] {
                self.t.repo.git(&["remote", "add", remote, "unused"]);
            }
            self.t.repo.git(&[
                "update-ref",
                "refs/remotes/bottle/a/genie/x",
                &self.other_tip,
            ]);
            self.review(&["genie/x", "--from", &self.base]);
        }
    }

    fn at(mode: &str, working: &str) -> (String, String) {
        (mode.to_string(), working.to_string())
    }

    #[test]
    fn it_pauses_this_review_and_reads_the_other() {
        let f = set_up();
        let out = f.review(&["other", "--from", &f.base]);
        assert_eq!(at("read", "refs/heads/other"), f.r#where());
        assert_eq!(
            "refs/heads/curate/other",
            f.t.repo.git(&["symbolic-ref", "HEAD"])
        );
        assert_eq!(f.t.repo.short_status(), ["?? g.txt"]); // other's work, unread
        assert!(out.contains("the review of 'wip' is paused"), "{out}");
    }

    #[test]
    fn coming_back_finds_the_approvals_where_they_were() {
        let f = set_up();
        f.review(&["other", "--from", &f.base]);
        f.t.repo.git(&["add", "g.txt"]); // an approval over there too
        f.review(&["wip"]);
        assert_eq!(at("read", "refs/heads/wip"), f.r#where());
        assert_eq!(
            sorted(f.t.repo.short_status()),
            sorted(vec!["A  wip.txt".to_string(), " M f.txt".to_string()])
        );
        f.review(&["other"]);
        assert_eq!(f.t.repo.short_status(), ["A  g.txt"]);
    }

    #[test]
    fn an_edit_the_working_line_doesnt_have_refuses_and_nothing_moves() {
        let f = set_up();
        f.t.repo.write("f.txt", "ONE\ntwo\nmine\n");
        let why = f.refused(&["other", "--from", &f.base]);
        assert!(why.contains("f.txt"), "{why}");
        assert!(why.contains("nothing has moved"), "{why}");
        assert_eq!(at("read", "refs/heads/wip"), f.r#where());
        assert_eq!("ONE\ntwo\nmine\n", f.t.repo.read("f.txt"));
        // the approval is still staged
        assert!(f.t.repo.short_status().contains(&"A  wip.txt".to_string()));
        assert_eq!("", f.t.repo.git(&["branch", "--list", "curate/other"]));
    }

    #[test]
    fn a_new_file_refuses_too() {
        let f = set_up();
        f.t.repo.write("notes.txt", "scratch\n");
        assert!(
            f.refused(&["other", "--from", &f.base])
                .contains("notes.txt")
        );
        assert_eq!(at("read", "refs/heads/wip"), f.r#where());
    }

    #[test]
    fn staged_in_write_mode_refuses() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.t.repo.write("staged.txt", "mine\n"); // git would carry this across
        f.t.repo.git(&["add", "staged.txt"]);
        assert!(
            f.refused(&["other", "--from", &f.base])
                .contains("staged.txt")
        );
        assert_eq!(at("write", "refs/heads/wip"), f.r#where());
    }

    #[test]
    fn approvals_alone_are_not_pending_changes() {
        // The staged wip.txt is an approval in read mode, and the review keeps it.
        let f = set_up();
        f.review(&["other", "--from", &f.base]);
        assert_eq!(at("read", "refs/heads/other"), f.r#where());
    }

    #[test]
    fn a_paused_fixup_waits_with_its_review() {
        let f = set_up();
        let session = f.t.repo.path.join(".git/curate/sessions/curate%2Fwip");
        fs::create_dir(session.join("fixup")).unwrap();
        fs::write(session.join("fixup/marker"), "paused\n").unwrap();
        f.review(&["other", "--from", &f.base]);
        assert_eq!(
            "paused\n",
            fs::read_to_string(session.join("fixup/marker")).unwrap()
        );
    }

    #[test]
    fn from_write_mode_too() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.review(&["other", "--from", &f.base]);
        assert_eq!(at("read", "refs/heads/other"), f.r#where());
    }

    #[test]
    fn no_review_there_and_no_base_off_a_terminal_refuses_before_moving() {
        let f = set_up();
        let why = f.refused(&["other"]);
        assert!(why.contains("curate review other --from <base>"), "{why}");
        assert_eq!(at("read", "refs/heads/wip"), f.r#where());
    }

    #[test]
    fn a_clean_line_left_over_from_a_lost_review_is_named_as_such() {
        let f = set_up();
        f.t.repo.git(&["branch", "curate/other", &f.base]);
        let why = f.refused(&["other", "--from", &f.base]);
        assert!(
            why.contains("curate/other already exists, but no review has it"),
            "{why}"
        );
        assert!(why.contains("with nothing 'other' doesn't have"), "{why}");
        assert!(why.contains("git branch -D curate/other"), "{why}");
        assert_eq!(at("read", "refs/heads/wip"), f.r#where());
    }

    #[test]
    fn and_says_when_it_has_commits_of_its_own() {
        let f = set_up();
        f.t.repo.git(&["branch", "curate/other", "wip"]);
        let why = f.refused(&["other", "--from", &f.base]);
        assert!(
            why.contains("with commits of its own: `git log other..curate/other`"),
            "{why}"
        );
    }

    #[test]
    fn from_is_only_for_beginning_one() {
        let f = set_up();
        f.review(&["other", "--from", &f.base]);
        let why = f.refused(&["wip", "--from", &f.base]);
        assert!(why.contains("has a review already"), "{why}");
    }

    #[test]
    fn the_branch_you_are_on_is_just_read() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.review(&["wip"]);
        assert_eq!(at("read", "refs/heads/wip"), f.r#where());
    }

    #[test]
    fn a_branch_only_on_a_remote_is_made_and_tracks_it() {
        let f = set_up();
        f.t.repo
            .git(&["update-ref", "refs/remotes/bottle/t/genie/x", &f.other_tip]);
        f.t.repo.git(&["remote", "add", "bottle/t", "unused"]);
        f.review(&["genie/x", "--from", &f.base]);
        assert_eq!(at("read", "refs/heads/genie/x"), f.r#where());
        assert_eq!(
            "bottle/t",
            f.t.repo.git(&["config", "branch.genie/x.remote"])
        );
    }

    #[test]
    fn another_remotes_branch_of_a_name_taken_here_is_read_with_its_remote() {
        let f = set_up();
        f.two_remotes_with_genie_x();
        let theirs = f.t.repo.git(&[
            "commit-tree",
            &format!("{}^{{tree}}", f.base),
            "-p",
            &f.base,
            "-m",
            "b's work",
        ]);
        f.t.repo
            .git(&["update-ref", "refs/remotes/bottle/b/genie/x", &theirs]);
        f.review(&["bottle/b/genie/x", "--from", &f.base]);
        assert_eq!(at("read", "refs/heads/genie/x@bottle/b"), f.r#where());
        // Its own remote's, so integrating it deletes that branch, not a's.
        assert_eq!(
            "bottle/b",
            f.t.repo.git(&["config", "branch.genie/x@bottle/b.remote"])
        );
        assert_eq!(
            "refs/heads/genie/x",
            f.t.repo.git(&["config", "branch.genie/x@bottle/b.merge"])
        );
        // The first is as it was.
        assert_eq!(
            "bottle/a",
            f.t.repo.git(&["config", "branch.genie/x.remote"])
        );
        assert_eq!(f.other_tip, f.t.repo.git(&["rev-parse", "genie/x"]));
    }

    /// b's built on a's. Moving genie/x there would leave it tracking a, and integrating it
    /// would delete a's branch, not b's.
    #[test]
    fn even_one_it_could_fast_forward_to() {
        let f = set_up();
        f.two_remotes_with_genie_x();
        let theirs = f.t.repo.git(&[
            "commit-tree",
            &format!("{}^{{tree}}", f.other_tip),
            "-p",
            &f.other_tip,
            "-m",
            "b's work on a's",
        ]);
        f.t.repo
            .git(&["update-ref", "refs/remotes/bottle/b/genie/x", &theirs]);
        f.t.repo.curate(&["write"]);
        f.t.repo.git(&["switch", "-q", "wip"]);
        f.review(&["bottle/b/genie/x", "--from", &f.base]);
        assert_eq!(f.other_tip, f.t.repo.git(&["rev-parse", "genie/x"]));
        assert_eq!(theirs, f.t.repo.git(&["rev-parse", "genie/x@bottle/b"]));
    }

    #[test]
    fn a_clean_line_is_not_a_branch_to_review() {
        let f = set_up();
        assert!(f.refused(&["curate/wip"]).contains("is a clean line"));
    }

    #[test]
    fn no_such_branch() {
        let f = set_up();
        assert!(f.refused(&["nope"]).contains("no branch named nope"));
    }

    #[test]
    fn no_branch_off_a_terminal_says_what_to_type() {
        let f = set_up();
        let why = f.refused(&[]);
        assert!(why.contains("curate review <branch>"), "{why}");
        assert!(why.contains("curate read"), "{why}");
    }
}

/// `curate status <branch>`: any review, the one you're in or not, by the branch it's of.
mod status_of_a_branch {
    use super::harness::fields;
    use super::review_another::set_up;

    #[test]
    fn the_review_you_are_in_and_one_paused() {
        let f = set_up();
        let wip_clean = f.t.repo.git(&["rev-parse", "curate/wip"]);
        f.review(&["other", "--from", &f.base]);
        let other = fields(
            &f.t.repo
                .curate(&["status", "--porcelain", "other"])
                .ok()
                .stdout,
        );
        assert_eq!(other["working"], "refs/heads/other");
        assert_eq!(other["clean"], "refs/heads/curate/other");
        assert_eq!(other["base"], f.base);
        assert_eq!(other["current"], "yes");
        let wip = fields(
            &f.t.repo
                .curate(&["status", "--porcelain", "wip"])
                .ok()
                .stdout,
        );
        assert_eq!(wip["working"], "refs/heads/wip");
        assert_eq!(wip["base"], f.base);
        assert_eq!(wip["fixup"], "none");
        assert_eq!(wip["current"], "no");
        // By its clean line too, and nothing moved.
        let by_clean = fields(
            &f.t.repo
                .curate(&["status", "--porcelain", "curate/wip"])
                .ok()
                .stdout,
        );
        assert_eq!(by_clean["working"], "refs/heads/wip");
        assert_eq!(wip_clean, f.t.repo.git(&["rev-parse", "curate/wip"]));
        assert_eq!(f.t.repo.status_fields()["working"], "refs/heads/other");
        // In words, for a person.
        let said = f.t.repo.curate(&["status", "wip"]).ok().stdout;
        assert!(said.contains("Paused. `curate review wip`"), "{said}");
    }

    #[test]
    fn a_branch_with_no_review_has_nothing_to_say() {
        let f = set_up();
        let ran = f.t.repo.curate(&["status", "--porcelain", "other"]).ok();
        assert_eq!(ran.stdout.trim(), "");
        let said = f.t.repo.curate(&["status", "other"]).ok().stdout;
        assert!(said.contains("has no review"), "{said}");
    }

    #[test]
    fn a_remote_branch_by_the_branch_it_is_read_on() {
        let f = set_up();
        f.two_remotes_with_genie_x();
        let theirs = f.t.repo.git(&[
            "commit-tree",
            &format!("{}^{{tree}}", f.base),
            "-p",
            &f.base,
            "-m",
            "b's work",
        ]);
        f.t.repo
            .git(&["update-ref", "refs/remotes/bottle/b/genie/x", &theirs]);
        let none =
            f.t.repo
                .curate(&["status", "--porcelain", "bottle/b/genie/x"])
                .ok();
        assert_eq!(none.stdout.trim(), "", "a's review isn't b's");
        f.review(&["bottle/b/genie/x", "--from", &f.base]);
        let b = fields(
            &f.t.repo
                .curate(&["status", "--porcelain", "bottle/b/genie/x"])
                .ok()
                .stdout,
        );
        assert_eq!(b["working"], "refs/heads/genie/x@bottle/b");
        let a = fields(
            &f.t.repo
                .curate(&["status", "--porcelain", "bottle/a/genie/x"])
                .ok()
                .stdout,
        );
        assert_eq!(a["working"], "refs/heads/genie/x");
    }

    #[test]
    fn no_such_branch() {
        let f = set_up();
        let ran = f.t.repo.curate(&["status", "--porcelain", "nope"]);
        assert_ne!(ran.code, 0);
        assert!(
            ran.stderr.contains("no branch named nope"),
            "{}",
            ran.stderr
        );
    }
}
