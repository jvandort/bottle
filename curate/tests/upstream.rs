//! The working line follows its upstream while you read when something says to: `curate git`
//! with a fast-forward or a reset brings your files along, as unread, and leaves your approvals
//! alone. bottle does that when an agent pushes the branch. A fetch alone moves nothing.

mod harness;

/// `wip` tracks origin/wip. Someone else pushes to origin. You fetch while reading.
mod follow_upstream {
    use super::harness::{Case, git_in, sorted};
    use std::fs;
    use std::path::PathBuf;

    struct Fixture {
        t: Case,
        elsewhere: PathBuf,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("first");
        let origin = t.tmp().join("origin.git");
        let origin = origin.to_str().unwrap();
        t.repo.git(&[
            "clone",
            "-q",
            "--bare",
            t.repo.path.to_str().unwrap(),
            origin,
        ]);
        t.repo.git(&["remote", "add", "origin", origin]);
        t.repo.git(&["fetch", "-q", "origin"]);
        t.repo
            .git(&["branch", "-q", "--set-upstream-to", "origin/wip"]);
        t.start(&base);
        assert_eq!(t.repo.curate(&["read"]).code, 0);
        t.repo.git(&["add", "f.txt"]); // approved
        let elsewhere = t.tmp().join("elsewhere");
        t.repo
            .git(&["clone", "-q", origin, elsewhere.to_str().unwrap()]);
        Fixture { t, elsewhere }
    }

    impl Fixture {
        fn push(&self, name: &str, text: &str) -> String {
            fs::write(self.elsewhere.join(name), text).unwrap();
            for args in [
                &["add", name][..],
                &[
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-q",
                    "-m",
                    name,
                ],
                &["push", "-q", "origin", "HEAD:wip"],
            ] {
                git_in(&self.elsewhere, args, &[]).ok();
            }
            git_in(&self.elsewhere, &["rev-parse", "HEAD"], &[])
                .stdout
                .trim()
                .to_string()
        }

        fn fetch(&self) -> String {
            let result = self.t.repo.git_ran(&["fetch", "-q", "origin"]).ok();
            result.stderr
        }
    }

    /// What bottle runs, in read mode, to bring the working line to what was pushed.
    fn follow(f: &Fixture, how: &[&str]) -> i32 {
        let mut args = vec!["git"];
        args.extend(how);
        args.push("origin/wip");
        f.t.repo.curate(&args).code
    }

    #[test]
    fn a_fetch_alone_moves_nothing() {
        let f = set_up();
        let tip = f.t.repo.git(&["rev-parse", "wip"]);
        f.push("g.txt", "new\n");
        assert_eq!("", f.fetch());
        assert_eq!(tip, f.t.repo.git(&["rev-parse", "wip"]));
    }

    #[test]
    fn curate_git_brings_the_working_line_and_your_files_along_as_unread() {
        let f = set_up();
        let pushed = f.push("g.txt", "new\n");
        f.fetch();
        assert_eq!(follow(&f, &["merge", "--ff-only", "-q"]), 0);
        assert_eq!(pushed, f.t.repo.git(&["rev-parse", "wip"]));
        assert_eq!("new\n", f.t.repo.read("g.txt"));
        assert_eq!(
            "refs/heads/curate/wip",
            f.t.repo.git(&["symbolic-ref", "HEAD"])
        );
        assert_eq!(
            ["?? g.txt", "M  f.txt"],
            &sorted(f.t.repo.short_status())[..]
        );
        // Write mode finds the new tip clean, and the approval comes back.
        assert_eq!(f.t.repo.curate(&["write"]).code, 0);
        assert!(f.t.repo.short_status().is_empty());
        assert_eq!(f.t.repo.curate(&["read"]).code, 0);
        assert!(f.t.repo.short_status().contains(&"M  f.txt".to_string()));
    }

    #[test]
    fn a_rewrite_is_followed_by_a_reset_that_keeps_your_edits() {
        let f = set_up();
        f.t.repo.write("mine.txt", "not committed\n");
        // Someone rewrites wip: its last commit replaced, force-pushed.
        fs::write(f.elsewhere.join("h.txt"), "instead\n").unwrap();
        for args in [
            &["add", "h.txt"][..],
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--amend",
                "-m",
                "h",
            ],
            &["push", "-q", "-f", "origin", "HEAD:wip"],
        ] {
            git_in(&f.elsewhere, args, &[]).ok();
        }
        let rewritten = git_in(&f.elsewhere, &["rev-parse", "HEAD"], &[])
            .stdout
            .trim()
            .to_string();
        f.fetch();
        assert_eq!(follow(&f, &["reset", "-q", "--keep"]), 0);
        assert_eq!(rewritten, f.t.repo.git(&["rev-parse", "wip"]));
        assert_eq!("instead\n", f.t.repo.read("h.txt"));
        assert_eq!("not committed\n", f.t.repo.read("mine.txt"));
        assert_eq!(
            "refs/heads/curate/wip",
            f.t.repo.git(&["symbolic-ref", "HEAD"])
        );
    }

    #[test]
    fn not_over_an_edit_in_the_way() {
        let f = set_up();
        let tip = f.t.repo.git(&["rev-parse", "wip"]);
        f.t.repo.write("f.txt", "ONE\ntwo\nmine\n");
        f.push("f.txt", "ONE\nTWO\nthree\n");
        f.fetch();
        assert_ne!(follow(&f, &["merge", "--ff-only", "-q"]), 0);
        assert_eq!(tip, f.t.repo.git(&["rev-parse", "wip"]));
        assert_eq!("ONE\ntwo\nmine\n", f.t.repo.read("f.txt"));
        assert_eq!(
            "refs/heads/curate/wip",
            f.t.repo.git(&["symbolic-ref", "HEAD"])
        );
    }

    #[test]
    fn an_older_curates_reference_transaction_hook_is_deleted_and_yours_kept() {
        let f = set_up();
        let hook = f.t.repo.path.join(".git/hooks/reference-transaction");
        fs::write(
            &hook,
            "#!/bin/sh\n# installed by curate; safe to delete\nexit 0\n",
        )
        .unwrap();
        assert_eq!(f.t.repo.curate(&["status"]).code, 0);
        assert!(!hook.exists());
        fs::write(&hook, "#!/bin/sh\n# yours\nexit 0\n").unwrap();
        assert_eq!(f.t.repo.curate(&["status"]).code, 0);
        assert!(hook.exists());
    }
}
