//! `curate git <command>`: one command that borrows write mode and gives it back.

mod harness;

mod git_verb {
    use super::harness::{Case, When};
    use std::os::unix::fs::PermissionsExt;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.write("junk.txt", "debug\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t
    }

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    /// In read mode HEAD is the clean line, so the log is the wrong one.
    #[test]
    fn it_runs_git_against_the_working_line() {
        let t = set_up();
        let result = t.repo.curate(&["git", "log", "--format=%s"]).ok();
        assert_eq!(lines(&result.stdout), ["their work", "base"]);
    }

    #[test]
    fn and_comes_back_to_review_mode() {
        let t = set_up();
        t.repo.curate(&["git", "log", "--oneline"]);
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "read");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), fields["clean"]);
    }

    #[test]
    fn approvals_survive_the_round_trip() {
        let t = set_up();
        t.repo.git(&["add", "f.txt"]);
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["git", "status", "--short"]);
        assert_eq!(t.repo.index_tree(None), approved);
    }

    /// Not the review to-do list, which is what `git status` already is.
    #[test]
    fn the_status_it_shows_is_the_working_line_s() {
        let t = set_up();
        let result = t.repo.curate(&["git", "status", "--short"]);
        assert_eq!(result.stdout, "", "{}", result.stdout);
    }

    #[test]
    fn a_failing_command_still_comes_back() {
        let t = set_up();
        let result = t.repo.curate(&["git", "no-such-command"]);
        assert_ne!(result.code, 0);
        assert_eq!(t.repo.status_fields()["mode"], "read");
    }

    #[test]
    fn the_exit_code_is_git_s() {
        let t = set_up();
        let result = t
            .repo
            .curate(&["git", "rev-parse", "--verify", "-q", "nope"]);
        assert_eq!(result.code, 1);
    }

    #[test]
    fn it_does_not_touch_a_single_file() {
        let t = set_up();
        let before = t.repo.mtimes();
        t.repo.curate(&["git", "log", "--oneline"]);
        assert_eq!(t.repo.mtimes(), before);
    }

    #[test]
    fn in_write_mode_it_is_just_git() {
        let t = set_up();
        t.repo.curate(&["write"]);
        let result = t.repo.curate(&["git", "log", "--format=%s"]);
        assert_eq!(lines(&result.stdout), ["their work", "base"]);
        assert_eq!(t.repo.status_fields()["mode"], "write");
    }

    #[test]
    fn with_no_review_at_all_it_is_still_just_git() {
        let t = set_up();
        t.repo.curate(&["write"]);
        t.repo.curate(&["drop", "wip"]);
        let result = t.repo.curate(&["git", "log", "--format=%s"]).ok();
        assert_eq!(lines(&result.stdout), ["their work", "base"]);
    }

    /// It is a way of typing `git`, so it should read like one.
    #[test]
    fn it_says_nothing_of_its_own_when_all_goes_well() {
        let t = set_up();
        let result = t.repo.curate(&["git", "log", "--format=%s", "-1"]);
        assert_eq!(result.stderr, "");
    }

    #[test]
    fn no_command_is_refused() {
        let t = set_up();
        let result = t.repo.curate(&["git"]);
        assert_eq!(result.code, 1);
        assert!(result.stderr.contains("usage"), "{}", result.stderr);
        assert_eq!(t.repo.status_fields()["mode"], "read");
    }

    /// Ctrl-C reaches git and curate both, as the terminal's foreground group. Git stops, and
    /// curate outlives it to put the review back. When curate's own cat-file went with git, it
    /// stayed in write mode, saying "'curate/wip' does not exist".
    #[test]
    fn an_interrupted_command_still_comes_back() {
        let t = set_up();
        // A git that says it's running, then waits for what's typed.
        let (code, out) = t.on_a_terminal_ran(
            &["git", "-c", "alias.wait=!echo waiting; cat", "wait"],
            &["\x03"],
            When::Said("waiting"),
            "xterm-256color",
            &[],
        );
        assert_eq!(code, Some(130), "{out}");
        assert!(!out.contains("does not exist"), "{out}");
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "read");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), fields["clean"]);
    }

    /// The same Ctrl-C, after curate has borrowed write mode and before git has started: git never
    /// starts, and the review comes back. A git first on PATH holds curate there: the one moving
    /// HEAD to the working line says so on the terminal, then waits, outliving the Ctrl-C itself.
    #[test]
    fn a_command_interrupted_before_it_starts_still_comes_back() {
        let t = set_up();
        let bin = t.tmp().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let git = bin.join("git");
        let which = std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap();
        let real = String::from_utf8(which.stdout).unwrap().trim().to_string();
        std::fs::write(
            &git,
            format!(
                "#!/bin/sh\ncase \"$*\" in *\"curate: write mode\"*)\n  trap '' INT\n  echo switching > /dev/tty\n  sleep 1 ;;\nesac\nexec {real} \"$@\"\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let (code, out) = t.on_a_terminal_ran(
            &["git", "-c", "alias.wait=!echo started; cat", "wait"],
            &["\x03"],
            When::Said("switching"),
            "xterm-256color",
            &[("PATH", &path)],
        );
        assert_eq!(code, Some(130), "{out}");
        assert!(!out.contains("started"), "git ran: {out}");
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "read", "{out}");
        assert_eq!(t.repo.git(&["symbolic-ref", "HEAD"]), fields["clean"]);
    }
}

/// The use it exists for: keeping up with a working line someone else writes.
mod writing_through_it {
    use super::harness::Case;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t
    }

    #[test]
    fn a_commit_lands_on_the_working_line_and_the_review_returns() {
        let t = set_up();
        t.repo.curate(&[
            "git",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "from write mode",
        ]);
        assert_eq!(t.repo.log("wip")[0], "from write mode");
        assert_eq!(t.repo.status_fields()["mode"], "read");
        assert_eq!(
            t.repo.git(&["symbolic-ref", "HEAD"]),
            t.repo.status_fields()["clean"]
        );
    }

    /// Approvals are content, so what comes back unread is what is new.
    #[test]
    fn pulling_a_new_commit_leaves_only_it_unreviewed() {
        let t = set_up();
        t.repo.git(&["add", "-A"]);
        t.repo.git(&["commit", "-q", "-m", "Everything"]); // review finished
        assert!(t.repo.short_status().is_empty());
        t.repo.write("g.txt", "theirs\n");
        t.repo.curate(&["git", "add", "g.txt"]);
        t.repo
            .curate(&["git", "commit", "-q", "-m", "more of theirs"]);
        assert_eq!(t.repo.status_fields()["mode"], "read");
        assert_eq!(t.repo.short_status(), ["?? g.txt"]);
    }
}

/// A command that checks something else out has nowhere to come back to.
mod moving_head {
    use super::harness::Case;

    fn set_up() -> Case {
        let t = Case::new();
        let base = t.make_base();
        t.repo.git(&["branch", "elsewhere", &base]);
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        t.start(&base);
        t.repo.curate(&["read"]);
        t.repo.git(&["add", "-A"]);
        t.repo.git(&["commit", "-q", "-m", "Everything"]); // so git allows it
        t
    }

    #[test]
    fn it_leaves_the_review_and_says_so() {
        let t = set_up();
        let result = t.repo.curate(&["git", "switch", "-q", "elsewhere"]);
        assert_eq!(
            t.repo.git(&["symbolic-ref", "HEAD"]),
            "refs/heads/elsewhere"
        );
        let fields = t.repo.status_fields();
        assert_eq!(fields["mode"], "none");
        // Leaving the branch in write mode is ordinary.
        assert_eq!(fields["consistent"], "yes");
        assert!(
            result.stderr.contains("no\n        review to come back to"),
            "{}",
            result.stderr
        );
        assert!(
            result.stderr.contains("git switch wip && curate read"),
            "{}",
            result.stderr
        );
    }

    #[test]
    fn and_the_approved_set_is_still_there_afterwards() {
        let t = set_up();
        let approved = t.repo.index_tree(None);
        t.repo.curate(&["git", "switch", "-q", "elsewhere"]);
        t.repo.git(&["switch", "-q", "wip"]);
        t.repo.curate(&["read"]);
        assert_eq!(t.repo.index_tree(None), approved);
    }
}
