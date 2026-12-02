//! The working line follows its upstream while you read. A fetch that moves it brings your
//! files along, as unread, and leaves your approvals alone.

mod harness;

/// `wip` tracks origin/wip. Someone else pushes to origin. You fetch while reading.
mod follow_upstream {
    use super::harness::{Case, git_in};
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
                let ran = git_in(&self.elsewhere, args, &[]);
                assert_eq!(ran.code, 0, "{}", ran.stderr);
            }
            git_in(&self.elsewhere, &["rev-parse", "HEAD"], &[])
                .stdout
                .trim()
                .to_string()
        }

        fn fetch(&self) -> String {
            let result = self.t.repo.git_ran(&["fetch", "-q", "origin"]);
            assert_eq!(result.code, 0, "{}", result.stderr);
            result.stderr
        }
    }

    fn sorted(mut v: Vec<String>) -> Vec<String> {
        v.sort();
        v
    }

    #[test]
    fn a_fetch_brings_the_working_line_and_your_files_along_as_unread() {
        let f = set_up();
        let pushed = f.push("g.txt", "new\n");
        let said = f.fetch();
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
        assert!(said.contains("'wip' followed origin/wip"), "{said}");
    }

    #[test]
    fn write_mode_finds_the_new_tip_clean() {
        let f = set_up();
        f.push("g.txt", "new\n");
        f.fetch();
        assert_eq!(f.t.repo.curate(&["write"]).code, 0);
        assert!(f.t.repo.short_status().is_empty());
        assert_eq!(f.t.repo.curate(&["read"]).code, 0);
        // The approval came back.
        assert!(f.t.repo.short_status().contains(&"M  f.txt".to_string()));
    }

    #[test]
    fn not_over_an_edit_in_the_way() {
        let f = set_up();
        let tip = f.t.repo.git(&["rev-parse", "wip"]);
        f.t.repo.write("f.txt", "ONE\ntwo\nmine\n");
        f.push("f.txt", "ONE\nTWO\nthree\n");
        let said = f.fetch();
        assert_eq!(tip, f.t.repo.git(&["rev-parse", "wip"]));
        assert_eq!("ONE\ntwo\nmine\n", f.t.repo.read("f.txt"));
        assert!(said.contains("stayed where it was"), "{said}");
    }

    #[test]
    fn not_over_commits_the_working_line_has_and_upstream_doesnt() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.t.repo.write("mine.txt", "mine\n");
        let mine = f.t.repo.commit_all("mine");
        f.t.repo.curate(&["read"]);
        f.push("g.txt", "new\n");
        let said = f.fetch();
        assert_eq!(mine, f.t.repo.git(&["rev-parse", "wip"]));
        assert!(said.contains("curate git pull"), "{said}");
    }

    #[test]
    fn write_mode_is_left_to_you() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        let tip = f.t.repo.git(&["rev-parse", "wip"]);
        f.push("g.txt", "new\n");
        assert_eq!("", f.fetch());
        assert_eq!(tip, f.t.repo.git(&["rev-parse", "wip"]));
    }

    #[test]
    fn the_hook_is_installed_with_the_others() {
        let f = set_up();
        let hook = f.t.repo.path.join(".git/hooks/reference-transaction");
        assert!(
            fs::read_to_string(hook)
                .unwrap()
                .contains("installed by curate")
        );
    }
}
