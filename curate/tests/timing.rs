//! The log. Every command leaves a line saying when it ran and how long it took.
//!
//! The point is the command that felt slow and is not slow the second time, so nothing here is
//! opt-in. The entry has to be there already when you go looking.

mod harness;

mod timing {
    use super::harness::{Case, When, run};
    use regex::Regex;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    const ENTRY: &str = r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}\S* pid \d+ \d+\.\d{3}s \((?:waited for you \d+\.\d{3}s; )?subprocesses \d+\.\d{3}s in \d+(?:; lookups \d+\.\d{3}s in \d+)?\) exit (\S+): curate (.*)$";

    struct Fixture {
        t: Case,
        base: String,
        log: PathBuf,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let base = t.make_base();
        t.repo.write("f.txt", "ONE\ntwo\nthree\n");
        t.repo.commit_all("their work");
        let log = t.repo.path.join(".git/curate/log");
        Fixture { t, base, log }
    }

    impl Fixture {
        fn text(&self) -> String {
            fs::read_to_string(&self.log).unwrap()
        }

        fn entries(&self) -> Vec<(String, String)> {
            let entry = Regex::new(ENTRY).unwrap();
            self.text()
                .lines()
                .filter_map(|line| entry.captures(line))
                .map(|m| (m[1].to_string(), m[2].to_string()))
                .collect()
        }

        fn commands(&self) -> Vec<String> {
            self.entries().into_iter().map(|(_, cmd)| cmd).collect()
        }

        fn curate(&self, args: &[&str]) {
            self.curate_slow(args, "1");
        }

        fn curate_slow(&self, args: &[&str], slow: &str) {
            self.t.repo.curate_env(args, &[("CURATE_SLOW", slow)]);
        }
    }

    #[test]
    fn every_command_is_logged_with_when_and_how_long() {
        let f = set_up();
        f.t.start(&f.base);
        f.curate(&["status"]);
        f.curate(&["no-such-command"]);
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            f.entries(),
            [
                pair("0", &format!("start --from {}", f.base)),
                pair("0", "status"),
                pair("1", "no-such-command"),
            ]
        );
    }

    #[test]
    fn a_slow_one_lists_every_git_it_ran() {
        let f = set_up();
        f.t.start(&f.base);
        f.curate_slow(&["status"], "0");
        let text = f.text();
        let details: Vec<&str> = text.lines().filter(|l| l.starts_with("    +")).collect();
        let git = Regex::new(r"^    \+\d+\.\d{3}s \d+\.\d{3}s git ").unwrap();
        assert!(details.iter().any(|d| git.is_match(d)), "{details:?}");
        // What was asked of the cat-file process is listed too, by name, apart from the gits.
        let lookup = Regex::new(r"^    \+\d+\.\d{3}s \d+\.\d{3}s \(lookup\) ").unwrap();
        assert!(details.iter().any(|d| lookup.is_match(d)), "{details:?}");
    }

    /// `git add` in read mode is the user's, and runs post-index-change. The ones git fires
    /// under curate's own git return at once.
    #[test]
    fn a_hook_you_fired_is_logged_and_curates_own_are_not() {
        let f = set_up();
        f.t.start(&f.base);
        f.curate(&["read"]);
        f.t.repo.git(&["add", "f.txt"]);
        assert_eq!(
            f.commands(),
            [
                format!("start --from {}", f.base),
                "read".to_string(),
                "hook post-index-change 0 0".to_string(),
            ]
        );
    }

    /// The case that prompted it: a read to write switch that took 6s, 6.1 of them a refresh
    /// hashing the whole tree, because read-tree -m had failed and the log could not say why.
    #[test]
    fn a_lost_stat_cache_is_noted_however_fast() {
        let f = set_up();
        f.t.start(&f.base);
        f.curate(&["read"]);
        remove_all_named(f.log.parent().unwrap(), "index.write");
        let blob = f.t.repo.git(&["hash-object", "-w", "f.txt"]);
        let info = format!("100644 {blob} 1\tunmerged.txt\n");
        let ran = run(
            Command::new("git")
                .args(["update-index", "--index-info"])
                .current_dir(&f.t.repo.path),
            Some(info.as_bytes()),
        );
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        f.curate_slow(&["write"], "1000");
        let text = f.text();
        let notes: Vec<&str> = text.lines().filter(|l| l.contains(" note: ")).collect();
        assert_eq!(notes.len(), 2, "{text}");
        let rebuilding =
            Regex::new(r"^    \+\d+\.\d{3}s note: rebuilding index\.write from ").unwrap();
        assert!(rebuilding.is_match(notes[0]), "{}", notes[0]);
        let failed = Regex::new(
            r"note: read-tree -m -i \S+ over a copy of the live index failed, exit \d+: .*resolve.*; read without it",
        )
        .unwrap();
        assert!(failed.is_match(notes[1]), "{}", notes[1]);
    }

    fn remove_all_named(dir: &Path, name: &str) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                remove_all_named(&entry.path(), name);
            } else if entry.file_name() == name {
                fs::remove_file(entry.path()).unwrap();
            }
        }
    }

    /// Whether .git/curate exists is how curate knows there is anything here, so the log must
    /// never be what creates it.
    #[test]
    fn nothing_is_written_where_there_is_no_review() {
        let f = set_up();
        f.curate(&["status"]);
        assert!(!f.log.parent().unwrap().exists());
    }

    /// The case that prompted it: 19s for a `curate read`, of which 14 were the base list
    /// waiting for someone to choose.
    #[test]
    fn waiting_for_an_answer_is_not_counted_as_slow() {
        let f = set_up();
        // Longer together than the 1s CURATE_SLOW that makes a command slow. So the log saying it
        // wasn't slow is the waits left out.
        let pause = When::Pausing(Duration::from_millis(600));
        f.t.on_a_terminal_ran(&["start"], &["\r", "\r"], pause, "xterm-256color", &[]);
        let text = f.text();
        let line = text.lines().last().unwrap();
        let found = Regex::new(r"\(waited for you (\d+\.\d{3})s; subprocesses \S+ in (\d+)[;)]")
            .unwrap()
            .captures(line)
            .unwrap_or_else(|| panic!("{line}"));
        let waited: f64 = found[1].parse().unwrap();
        let ran: u32 = found[2].parse().unwrap();
        assert!(waited >= 1.2, "the pauses before the keys");
        assert!(ran > 5, "the git it ran, not the two waits");
        assert_eq!(
            text.lines().count(),
            1,
            "the wait alone does not make it slow"
        );
    }

    #[test]
    fn a_full_log_is_kept_as_log_1_and_started_again() {
        let f = set_up();
        f.t.start(&f.base);
        fs::write(&f.log, "x".repeat(1 << 20) + "\n").unwrap();
        f.curate(&["status"]);
        let kept = fs::metadata(f.log.with_file_name("log.1")).unwrap().len();
        assert_eq!(kept, (1 << 20) + 1);
        assert_eq!(f.commands(), ["status"]);
    }

    #[test]
    fn a_curate_slow_that_is_not_a_number_is_the_default() {
        let f = set_up();
        f.t.start(&f.base);
        let result = f.t.repo.curate_env(&["status"], &[("CURATE_SLOW", "soon")]);
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert_eq!(f.commands().last().unwrap(), "status");
    }
}
