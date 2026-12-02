//! The hooks, and surviving the path inside them going stale.
//!
//! A hook holds an absolute path to curate. Renaming the checkout, moving it, or, as happened,
//! turning the file it names into a directory leaves git running something that is not curate,
//! on every commit, until someone traces it.

mod harness;

mod hooks {
    use super::harness::{Case, Ran};
    use std::fs;
    use std::path::PathBuf;

    struct Fixture {
        t: Case,
        base: String,
        hooks: PathBuf,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        let hooks = t.repo.path.join(".git/hooks");
        Fixture { t, base, hooks }
    }

    const MINE: &str = "#!/bin/sh\necho mine\n";

    impl Fixture {
        fn point_hooks_at(&self, target: &str) {
            for name in ["post-commit", "post-index-change", "post-checkout"] {
                let path = self.hooks.join(name);
                let text = fs::read_to_string(&path).unwrap();
                let pointed: Vec<String> = text
                    .split('\n')
                    .map(|line| {
                        if line.starts_with("CURATE=") {
                            format!("CURATE=\"{target}\"")
                        } else {
                            line.to_string()
                        }
                    })
                    .collect();
                fs::write(&path, pointed.join("\n")).unwrap();
            }
        }

        fn commit_something(&self) -> Ran {
            self.t.repo.write("g.txt", "more\n");
            self.t.repo.git(&["add", "-A"]);
            self.t.repo.git_ran(&["commit", "-m", "x"])
        }

        fn hook(&self, name: &str) -> String {
            fs::read_to_string(self.hooks.join(name)).unwrap()
        }
    }

    #[test]
    fn a_hook_naming_a_curate_that_is_gone_says_nothing() {
        let f = set_up();
        f.point_hooks_at(f.t.repo.path.join("not-here").to_str().unwrap());
        let result = f.commit_something();
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(result.stderr, "");
    }

    /// The actual failure: `curate/curate` became a package.
    #[test]
    fn nor_one_naming_a_directory() {
        let f = set_up();
        let directory = f.t.repo.path.join("nowdir");
        fs::create_dir(&directory).unwrap();
        f.point_hooks_at(directory.to_str().unwrap());
        let result = f.commit_something();
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!result.stderr.contains("__main__"), "{}", result.stderr);
        assert_eq!(result.stderr, "");
    }

    /// `status` is deliberately not one. It reports rather than repairs.
    #[test]
    fn any_ordinary_command_repairs_a_stale_path() {
        let f = set_up();
        f.point_hooks_at("/gone");
        assert_eq!(f.t.repo.curate(&["list"]).code, 0);
        for name in ["post-commit", "post-index-change", "post-checkout"] {
            assert!(!f.hook(name).contains("CURATE=\"/gone\""), "{name}");
        }
    }

    #[test]
    fn a_hook_that_is_not_ours_is_left_alone() {
        let f = set_up();
        fs::write(f.hooks.join("post-commit"), MINE).unwrap();
        f.t.repo.curate(&["list"]);
        assert_eq!(f.hook("post-commit"), MINE);
    }

    /// Saying it once, at `start`, is not enough.
    ///
    /// git-lfs ships a post-checkout and a post-commit, so this is the ordinary case rather than
    /// the odd one, and what it costs, approvals that are only durable at the next command, is
    /// invisible until you need them.
    #[test]
    fn a_hook_that_is_not_ours_is_reported_every_time() {
        let f = set_up();
        fs::write(f.hooks.join("post-index-change"), MINE).unwrap();
        assert_eq!(f.t.repo.status_fields()["hooks"], "partial");
        let report = f.t.repo.curate(&["status"]).stdout;
        assert!(report.contains("post-index-change"), "{report}");
        assert!(
            report.contains("hook post-index-change \"$@\""),
            "should say how to chain it"
        );
    }

    #[test]
    fn start_says_which_hooks_of_yours_it_left_alone() {
        let f = set_up();
        f.t.repo.curate(&["drop", "wip"]);
        fs::write(f.hooks.join("post-commit"), MINE).unwrap();
        let result = f.t.repo.curate(&["start", "--from", &f.base]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(
            result
                .stderr
                .contains("leaving your existing post-commit hook alone"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn but_not_on_every_other_command() {
        let f = set_up();
        fs::write(f.hooks.join("post-commit"), MINE).unwrap();
        for verb in ["list", "read", "write"] {
            let stderr = f.t.repo.curate(&[verb]).stderr;
            assert!(
                !stderr.contains("leaving your existing"),
                "{verb}: {stderr}"
            );
        }
    }

    /// `git commit -a` stages into a temporary index, which the post-index-change hook leaves
    /// alone. post-commit records it instead.
    #[test]
    fn commit_all_in_review_mode_is_recorded_at_once() {
        let f = set_up();
        f.t.repo.curate(&["read"]);
        f.t.repo.git(&["commit", "-q", "-a", "-m", "all of it"]);
        let reference =
            f.t.repo
                .git(&["for-each-ref", "--format=%(refname)", "refs/curate"]);
        assert_eq!(f.t.repo.tree_of(&reference), f.t.repo.tree_of("curate/wip"));
    }

    /// With someone else's post-index-change, an approval reaches the ref at the next command,
    /// which has to be every command, a switch included.
    #[test]
    fn switching_records_what_a_foreign_hook_kept_from_curate() {
        let f = set_up();
        fs::write(f.hooks.join("post-index-change"), "#!/bin/sh\nexit 0\n").unwrap();
        f.t.repo.curate(&["read"]);
        f.t.repo.git(&["add", "f.txt"]);
        let approved = f.t.repo.index_tree(None);
        f.t.repo.curate(&["write"]);
        let reference =
            f.t.repo
                .git(&["for-each-ref", "--format=%(refname)", "refs/curate"]);
        assert_eq!(f.t.repo.tree_of(&reference), approved);
    }

    #[test]
    fn hooks_are_ok_when_they_are_all_ours() {
        let f = set_up();
        assert_eq!(f.t.repo.status_fields()["hooks"], "ok");
        assert_eq!(f.t.repo.status_fields()["problems"], "0");
    }
}
