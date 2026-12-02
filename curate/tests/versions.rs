//! The state-layout version, and what happens either side of it.
//!
//! See STATE_VERSION in curate's state.rs for when to bump it and what a bump has to bring with
//! it.

mod harness;

mod versions {
    use super::harness::Case;
    use std::fs;
    use std::path::PathBuf;

    fn set_up() -> (Case, PathBuf) {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        let state = t.repo.path.join(".git/curate");
        (t, state)
    }

    #[test]
    fn the_tool_and_its_state_report_a_version() {
        let (t, state) = set_up();
        let result = t.repo.curate(&["--version"]);
        assert_eq!(result.code, 0);
        assert!(result.stdout.contains("curate"));
        assert!(state.join("version").exists());
    }

    #[test]
    fn state_from_a_newer_curate_is_refused_not_guessed_at() {
        let (t, state) = set_up();
        fs::write(state.join("version"), "99\n").unwrap();
        let result = t.repo.curate(&["read"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("99"), "{}", result.stderr);
    }

    #[test]
    fn state_from_an_older_curate_is_migrated() {
        let (t, state) = set_up();
        fs::write(state.join("version"), "0\n").unwrap();
        let result = t.repo.curate(&["list"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(
            result.stderr.contains("upgraded from version 0"),
            "{}",
            result.stderr
        );
        assert_eq!(
            fs::read_to_string(state.join("version")).unwrap().trim(),
            t.repo.state_version()
        );
    }

    /// The whole basis of the migration: index files are derived.
    #[test]
    fn and_migrating_costs_the_caches_but_not_the_approvals() {
        let (t, state) = set_up();
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["write"]);
        fs::write(state.join("version"), "0\n").unwrap();
        assert_eq!(t.repo.curate(&["list"]).code, 0);
        assert_eq!(caches(&state), Vec::<PathBuf>::new(), "a cache survived");
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.index_tree(None), approved, "approvals were lost");
    }

    /// Files named `index.*` anywhere under `dir`.
    fn caches(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                found.extend(caches(&entry.path()));
            } else if entry.file_name().to_string_lossy().starts_with("index.") {
                found.push(entry.path());
            }
        }
        found
    }

    /// No curate writes state without stamping it. Anything else is damage.
    #[test]
    fn a_missing_stamp_is_malformed_state() {
        let (t, state) = set_up();
        fs::remove_file(state.join("version")).unwrap();
        let result = t.repo.curate(&["list"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("malformed"), "{}", result.stderr);
        assert!(result.stderr.contains("is missing"), "{}", result.stderr);
    }

    #[test]
    fn so_is_a_stamp_that_is_not_a_number() {
        let (t, state) = set_up();
        fs::write(state.join("version"), "banana\n").unwrap();
        let result = t.repo.curate(&["list"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("malformed"), "{}", result.stderr);
    }

    /// Including status: there is no leniency to be had anywhere.
    #[test]
    fn malformed_state_refuses_every_command_alike() {
        let (t, state) = set_up();
        fs::remove_file(state.join("version")).unwrap();
        for verb in ["status", "write", "read", "list", "fixup"] {
            assert_eq!(t.repo.curate(&[verb]).code, 1, "{verb}");
        }
    }

    /// So an interrupted start leaves state that is recognisable.
    #[test]
    fn start_stamps_before_it_writes_anything_else() {
        let (_t, state) = set_up();
        assert!(state.join("version").exists());
    }
}

/// What status reports that curate cannot put right by itself.
mod problems {
    use super::harness::Case;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t
    }

    #[test]
    fn none_when_nothing_is_wrong() {
        let t = set_up();
        let result = t.repo.curate(&["status"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!result.stdout.contains("WRONG"), "{}", result.stdout);
        assert_eq!(t.repo.status_fields()["problems"], "0");
    }

    #[test]
    fn a_deleted_clean_line_is_reported() {
        let t = set_up();
        t.repo
            .git(&["update-ref", "-d", &t.repo.status_fields()["clean"]]);
        let result = t.repo.curate(&["status"]);
        assert!(
            result.stdout.contains("no longer exists"),
            "{}",
            result.stdout
        );
        assert_eq!(t.repo.status_fields()["problems"], "1");
    }

    /// Deleting a branch takes its reflog. HEAD's still has the commits.
    #[test]
    fn a_deleted_clean_line_suggests_something_that_works() {
        let t = set_up();
        let clean = t.repo.status_fields()["clean"].clone();
        let tip = t.repo.git(&["rev-parse", &clean]);
        t.repo.git(&["update-ref", "-d", &clean]);
        let said = t.repo.curate(&["status"]).stdout;
        let short = &clean["refs/heads/".len()..];
        assert!(said.contains("git reflog"), "{said}");
        assert!(
            said.contains(&format!("git branch {short} <oid>")),
            "{said}"
        );
        t.repo.git(&["branch", short, &tip]);
        assert_eq!(t.repo.status_fields()["problems"], "0");
    }

    #[test]
    fn a_deleted_working_line_is_reported() {
        let t = set_up();
        t.repo.curate(&["read"]);
        t.repo.git(&["update-ref", "-d", "refs/heads/wip"]);
        assert_eq!(t.repo.status_fields()["problems"], "1");
    }
}
