//! The entry point.
//!
//! The Python's test_launcher also ran curate from the repository root with PYTHONPATH set,
//! where the project directory could shadow the Python package. There's no package to shadow
//! now, so that test went with it.

mod harness;

mod launcher {
    use super::harness::Case;

    #[test]
    fn runs_from_an_unrelated_directory() {
        let t = Case::new();
        let result = t.repo.curate(&["--version"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
}

/// `curate` with nothing after it answers "where am I?".
mod bare {
    use super::harness::{CURATE, Case, run};
    use std::fs;
    use std::process::Command;

    #[test]
    fn with_no_review_it_explains_itself() {
        let t = Case::new();
        t.make_base();
        let out = t.repo.curate(&[]).stdout;
        assert!(out.contains("curate start --from <base>"), "{out}");
        assert!(out.contains("No review in this repository yet."), "{out}");
    }

    #[test]
    fn in_a_review_it_is_status() {
        let t = Case::new();
        t.start(&t.make_base());
        assert_eq!(t.repo.curate(&[]).stdout, t.repo.curate(&["status"]).stdout);
    }

    #[test]
    fn help_is_the_command_list() {
        let t = Case::new();
        let result = t.repo.curate(&["--help"]);
        assert_eq!(result.code, 0);
        assert!(result.stdout.contains("curate start --from <base>"));
    }

    #[test]
    fn outside_a_repository_it_says_so_and_nothing_else() {
        let t = Case::new();
        let outside = t.tmp().join("not-a-repo");
        fs::create_dir(&outside).unwrap();
        let ceiling = t.tmp().to_str().unwrap();
        let bare = run(
            Command::new(CURATE)
                .current_dir(&outside)
                .env("GIT_CEILING_DIRECTORIES", ceiling),
            None,
        );
        assert_eq!(
            (bare.code, bare.stdout.as_str()),
            (
                0,
                "curate only works inside a git repository. Run it in one.\n"
            )
        );
        let verb = run(
            Command::new(CURATE)
                .arg("status")
                .current_dir(&outside)
                .env("GIT_CEILING_DIRECTORIES", ceiling),
            None,
        );
        assert_eq!(verb.code, 1);
        assert!(
            verb.stderr.contains("not a git repository"),
            "{}",
            verb.stderr
        );
    }
}
