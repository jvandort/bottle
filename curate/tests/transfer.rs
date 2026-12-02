//! `curate transfer`: the review you are in, onto the branch that replaced it.

mod harness;

/// feature-1 under review, tracking a remote the agent pushes to.
mod transfer {
    use super::harness::Case;

    struct Fixture {
        t: Case,
        base: String,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let remote = t.repo.path.parent().unwrap().join("agent.git");
        let remote = remote.to_str().unwrap();
        t.repo.git(&["init", "-q", "--bare", remote]);
        t.repo.git(&["remote", "add", "agent", remote]);
        t.repo.write("a.txt", "a1\na2\na3\n");
        let base = t.repo.commit_all("base");
        t.repo.git(&["branch", "main"]);
        t.repo.git(&["switch", "-q", "-c", "feature-1"]);
        t.repo.write("a.txt", "A1\na2\na3\n");
        t.repo.write("b.txt", "B\n");
        t.repo.commit_all("agent work");
        t.repo.git(&["push", "-q", "-u", "agent", "feature-1"]);
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "a.txt"]);
        t.repo.git(&["commit", "-q", "-m", "Change a"]);
        t.repo.git(&["add", "b.txt"]); // approved, not committed
        Fixture { t, base }
    }

    impl Fixture {
        /// The agent's rebase, arriving on the remote and not yet fetched.
        fn agent_pushes(&self, name: &str, parent: &str, files: &[(&str, &str)]) -> String {
            let repo = &self.t.repo;
            let tree = repo.git(&["rev-parse", &format!("{parent}^{{tree}}")]);
            let idx = repo.path.parent().unwrap().join("agent-index");
            let env = [("GIT_INDEX_FILE", idx.to_str().unwrap())];
            repo.git_env(&["read-tree", &tree], &env);
            for (path, text) in files {
                let info = format!("100644,{},{path}", repo.blob(text));
                repo.git_env(&["update-index", "--add", "--cacheinfo", &info], &env);
            }
            let written = repo.git_env(&["write-tree"], &env);
            let commit = repo.git(&[
                "commit-tree",
                &written,
                "-p",
                parent,
                "-m",
                &format!("rebased into {name}"),
            ]);
            repo.git(&[
                "push",
                "-q",
                "agent",
                &format!("{commit}:refs/heads/{name}"),
            ]);
            repo.git(&["update-ref", "-d", &format!("refs/remotes/agent/{name}")]);
            commit
        }
    }

    const AB: &[(&str, &str)] = &[("a.txt", "A1\na2\na3\n"), ("b.txt", "B\n")];
    const ABC: &[(&str, &str)] = &[
        ("a.txt", "A1\na2\na3\n"),
        ("b.txt", "B\n"),
        ("c.txt", "C\n"),
    ];

    #[test]
    fn it_fetches_switches_copies_and_comes_back_in_review_mode() {
        let f = set_up();
        let new = f.agent_pushes("feature-2", &f.base, ABC);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["rev-parse", "feature-2"]), new);
        assert_eq!(
            f.t.repo
                .git(&["rev-parse", "--abbrev-ref", "feature-2@{upstream}"]),
            "agent/feature-2"
        );
        let fields = f.t.repo.status_fields();
        assert_eq!(fields["mode"], "read");
        assert_eq!(fields["working"], "refs/heads/feature-2");
        assert_eq!(f.t.repo.short_status(), ["A  b.txt", "?? c.txt"]);
        assert!(f.t.repo.curate(&["list"]).stdout.contains("feature-1"));
    }

    #[test]
    fn from_write_mode_it_comes_back_in_write_mode() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.agent_pushes("feature-2", &f.base, AB);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.status_fields()["mode"], "write");
        assert_eq!(
            f.t.repo.git(&["symbolic-ref", "HEAD"]),
            "refs/heads/feature-2"
        );
    }

    #[test]
    fn on_a_terminal_the_newest_branch_is_the_one_chosen() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, AB);
        let out = f.t.on_a_terminal(&["transfer"], &["\r"]);
        assert!(
            out.contains("Transfer the review of 'feature-1' to:"),
            "{out}"
        );
        assert!(out.contains("<show local>"), "{out}");
        let fields = f.t.repo.status_fields();
        assert_eq!(
            (fields["mode"].as_str(), fields["working"].as_str()),
            ("read", "refs/heads/feature-2")
        );
    }

    #[test]
    fn show_local_lists_local_branches() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, AB);
        f.t.repo.git(&["branch", "mine", &f.base]);
        let out = f.t.on_a_terminal(&["transfer"], &["j", "\r", "q"]);
        assert!(out.contains("mine"), "{out}");
        assert!(!out.contains("curate/feature-1  "), "{out}");
        assert_eq!(
            f.t.repo.git(&["symbolic-ref", "HEAD"]),
            "refs/heads/curate/feature-1"
        );
    }

    #[test]
    fn a_base_that_moved_is_asked_for_before_anything_changes() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.t.repo.git(&["switch", "-q", "main"]);
        f.t.repo.write("g.txt", "G\n");
        let moved = f.t.repo.commit_all("upstream");
        f.t.repo.git(&["switch", "-q", "feature-1"]);
        f.t.repo.curate(&["read"]);
        f.agent_pushes("feature-2", &moved, AB);
        let before = f.t.repo.git(&["for-each-ref", "refs/heads", "refs/curate"]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("--from"), "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["branch", "--list", "feature-2"]), "");
        assert_eq!(
            f.t.repo.git(&["symbolic-ref", "HEAD"]),
            "refs/heads/curate/feature-1"
        );
        assert_eq!(
            f.t.repo.git(&["for-each-ref", "refs/heads", "refs/curate"]),
            before,
            "the fetch is all that may have changed"
        );
    }

    #[test]
    fn a_branch_that_has_a_review_is_refused() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, AB);
        assert_eq!(f.t.repo.curate(&["transfer", "agent/feature-2"]).code, 0);
        f.t.repo.git(&["switch", "-q", "feature-1"]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("has a review already"),
            "{}",
            result.stderr
        );
    }

    /// Its local branch is a review's clean line, which no branch name says.
    #[test]
    fn a_clean_line_is_refused_wherever_it_was_pushed() {
        let f = set_up();
        f.t.repo.git(&["push", "-q", "agent", "curate/feature-1"]);
        let before = f.t.repo.git(&["for-each-ref", "refs/heads", "refs/curate"]);
        let result = f.t.repo.curate(&["transfer", "agent/curate/feature-1"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("is the clean line of a review"),
            "{}",
            result.stderr
        );
        assert_eq!(
            f.t.repo.git(&["for-each-ref", "refs/heads", "refs/curate"]),
            before
        );
    }

    /// The clean line's name collides, which start finds, and used to, after transfer had
    /// already moved you onto the new branch.
    #[test]
    fn what_start_would_refuse_is_refused_before_the_switch() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, AB);
        f.t.repo.git(&["branch", "curate/feature-2/x", &f.base]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("collides"), "{}", result.stderr);
        assert_eq!(
            f.t.repo.git(&["symbolic-ref", "HEAD"]),
            "refs/heads/curate/feature-1"
        );
        assert_eq!(f.t.repo.git(&["branch", "--list", "feature-2"]), "");
    }

    #[test]
    fn a_switch_git_refuses_puts_everything_back() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, ABC);
        f.t.repo.write("c.txt", "in the way\n");
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("git switch feature-2 failed"),
            "{}",
            result.stderr
        );
        assert_eq!(f.t.repo.git(&["branch", "--list", "feature-2"]), "");
        let fields = f.t.repo.status_fields();
        assert_eq!(
            (fields["mode"].as_str(), fields["working"].as_str()),
            ("read", "refs/heads/feature-1")
        );
    }

    #[test]
    fn a_local_branch_behind_the_remote_is_fast_forwarded() {
        let f = set_up();
        let pushed = f.agent_pushes("feature-2", &f.base, AB);
        f.t.repo.git(&["branch", "feature-2", &f.base]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["rev-parse", "feature-2"]), pushed);
    }

    #[test]
    fn and_put_back_where_it_was_if_the_switch_fails() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, ABC);
        f.t.repo.git(&["branch", "feature-2", &f.base]);
        f.t.repo.write("c.txt", "in the way\n");
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 1);
        assert_eq!(f.t.repo.git(&["rev-parse", "feature-2"]), f.base);
    }

    #[test]
    fn a_local_branch_that_diverged_is_refused() {
        let f = set_up();
        f.agent_pushes("feature-2", &f.base, AB);
        f.t.repo.git(&["branch", "feature-2", &f.base]);
        let mine = f.t.repo.git(&[
            "commit-tree",
            &f.t.repo.tree_of(&f.base),
            "-p",
            &f.base,
            "-m",
            "mine",
        ]);
        f.t.repo.git(&["update-ref", "refs/heads/feature-2", &mine]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("diverged"), "{}", result.stderr);
    }

    #[test]
    fn a_local_branch_ahead_of_the_remote_is_kept_as_it_is() {
        let f = set_up();
        let pushed = f.agent_pushes("feature-2", &f.base, AB);
        f.t.repo.git(&["fetch", "-q", "agent"]);
        let ahead = f.t.repo.git(&[
            "commit-tree",
            &f.t.repo.tree_of(&pushed),
            "-p",
            &pushed,
            "-m",
            "mine, on top",
        ]);
        f.t.repo.git(&["branch", "feature-2", &ahead]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.t.repo.git(&["rev-parse", "feature-2"]), ahead);
        assert_eq!(f.t.repo.status_fields()["working"], "refs/heads/feature-2");
    }

    /// Not every remote. One unrelated and unreachable is none of its business.
    #[test]
    fn only_the_remote_the_working_line_tracks_is_fetched() {
        let f = set_up();
        let gone = f.t.repo.path.parent().unwrap().join("gone.git");
        f.t.repo
            .git(&["remote", "add", "elsewhere", gone.to_str().unwrap()]);
        f.agent_pushes("feature-2", &f.base, AB);
        let result = f.t.repo.curate(&["transfer", "agent/feature-2"]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(!result.stderr.contains("failed"), "{}", result.stderr);
    }

    #[test]
    fn a_branch_that_does_not_exist_is_refused() {
        let f = set_up();
        let result = f.t.repo.curate(&["transfer", "no-such-branch"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("no branch no-such-branch"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn the_branch_already_under_review_is_refused() {
        let f = set_up();
        let result = f.t.repo.curate(&["transfer", "feature-1"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("the branch under review already"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn with_no_review_there_is_nothing_to_transfer() {
        let f = set_up();
        f.t.repo.curate(&["write"]);
        f.t.repo.git(&["switch", "-q", "main"]);
        let result = f.t.repo.curate(&["transfer", "agent/feature-1"]);
        assert_eq!(result.code, 1);
        assert!(
            result.stderr.contains("no review here"),
            "{}",
            result.stderr
        );
    }
}
