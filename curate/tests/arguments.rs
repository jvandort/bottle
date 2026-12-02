//! What each command takes, and what happens when it's given something else.

mod harness;

mod arguments {
    use super::harness::Case;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t
    }

    /// Every verb `curate --help` lists, with how it's typed.
    fn verbs(t: &Case) -> Vec<(String, String)> {
        let help = t.repo.curate(&["--help"]).ok().stdout;
        help.lines()
            .filter_map(|line| line.strip_prefix("  curate "))
            .map(|rest| {
                let usage = rest.split("  ").next().unwrap().to_string();
                (usage.split(' ').next().unwrap().to_string(), usage)
            })
            .collect()
    }

    #[test]
    fn a_flag_a_command_does_not_take_is_refused_with_how_to_type_it() {
        let t = set_up();
        let refs = ["for-each-ref"];
        let before = t.repo.git(&refs);
        for (verb, usage) in verbs(&t) {
            if verb == "git" {
                continue; // git's flags are git's
            }
            let result = t.repo.curate(&[&verb, "--nonsense"]);
            assert_eq!(result.code, 1, "{verb}: {}", result.stderr);
            assert!(
                result.stderr.contains("unexpected argument: --nonsense"),
                "{verb}: {}",
                result.stderr
            );
            assert!(
                result.stderr.contains(&format!("usage: curate {usage}")),
                "{verb}: {}",
                result.stderr
            );
        }
        assert_eq!(t.repo.git(&refs), before, "a refused command moved a ref");
    }

    #[test]
    fn so_is_one_argument_too_many() {
        let t = set_up();
        let result = t.repo.curate(&["drop", "wip", "other"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("usage: curate drop [<branch>]"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn a_flag_missing_its_value_says_what_it_should_be() {
        let t = set_up();
        let result = t.repo.curate(&["review", "wip", "--from"]);
        assert_eq!(result.code, 1);
        assert!(
            result
                .stderr
                .contains("--from needs the base the clean line starts at"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn git_takes_whatever_git_does() {
        let t = set_up();
        let result = t.repo.curate(&["git", "log", "--oneline", "-1"]).ok();
        assert!(result.stdout.contains("their work"), "{}", result.stdout);
    }
}
