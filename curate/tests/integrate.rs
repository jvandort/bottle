//! `curate integrate`: a finished review onto a branch, and the review gone.

mod harness;

use harness::{Case, Repo, command, run};
use std::path::{Path, PathBuf};

const GENIE: &[(&str, &str)] = &[
    ("GIT_AUTHOR_NAME", "genie"),
    ("GIT_AUTHOR_EMAIL", "genie@bottle.host"),
    ("GIT_AUTHOR_DATE", "2026-01-02T03:04:05+00:00"),
];
const JANE: &[(&str, &str)] = &[
    ("GIT_AUTHOR_NAME", "Jane"),
    ("GIT_AUTHOR_EMAIL", "jane@example.com"),
];

/// A bare repository at `path`.
fn bare(path: &Path) {
    run(
        command("git").args(["init", "-q", "--bare"]).arg(path),
        None,
    )
    .ok();
}

/// The branches of the repository at `path`, one per line.
fn branches_of(path: &Path) -> String {
    let ran = run(
        command("git")
            .arg("-C")
            .arg(path)
            .args(["branch", "--format=%(refname:short)"]),
        None,
    )
    .ok();
    ran.stdout.trim().to_string()
}

/// A working line on main, written by someone else, under review.
struct Integrating {
    t: Case,
    base: String,
}

impl Integrating {
    fn new() -> Integrating {
        let t = Case::new();
        t.repo.write("a.txt", "a\n");
        let base = t.repo.commit_all("base");
        t.repo.git(&["branch", "main"]);
        t.repo.git(&["switch", "-q", "-c", "feature"]);
        Integrating { t, base }
    }

    fn repo(&self) -> &Repo {
        &self.t.repo
    }

    fn commit(&self, message: &str, files: &[(&str, &str)], by: &[(&str, &str)]) -> String {
        for (path, text) in files {
            self.repo().write(path, text);
        }
        self.repo().git(&["add", "-A"]);
        self.repo().git_env(&["commit", "-q", "-m", message], by);
        self.repo().git(&["rev-parse", "HEAD"])
    }

    fn review_all(&self) {
        self.t.start(&self.base);
        self.repo().curate(&["read"]);
        self.repo().git(&["add", "-A"]);
    }

    fn integrate(&self, args: &[&str]) -> String {
        let mut all = vec!["integrate"];
        all.extend(args);
        let result = self.repo().curate(&all).ok();
        result.stdout
    }

    fn refused(&self, args: &[&str]) -> String {
        let before = self.repo().git(&["for-each-ref"]);
        let mut all = vec!["integrate"];
        all.extend(args);
        let result = self.repo().curate(&all);
        assert_eq!(result.code, 1, "{}", result.stdout);
        assert_eq!(
            self.repo().git(&["for-each-ref"]),
            before,
            "refused, yet changed"
        );
        result.stderr
    }

    fn author(&self, rev: &str) -> String {
        self.repo()
            .git(&["log", "-1", "--format=%an <%ae> %aI", rev])
    }

    fn list(&self) -> String {
        self.repo().curate(&["list"]).stdout.trim().to_string()
    }
}

mod adopting {
    use super::*;

    struct Fixture {
        i: Integrating,
        first: String,
        tip: String,
    }

    fn set_up() -> Fixture {
        let i = Integrating::new();
        let first = i.commit("Add b", &[("b.txt", "B\n")], GENIE);
        let tip = i.commit("Add c", &[("c.txt", "C\n")], GENIE);
        i.review_all();
        Fixture { i, first, tip }
    }

    #[test]
    fn adopted_commits_are_yours_with_their_dates_and_land_on_main() {
        let f = set_up();
        let r = f.i.repo();
        f.i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert_eq!(r.log("main"), ["Add c", "Add b", "base"]);
        let date = r.git(&["log", "-1", "--format=%aI", &f.tip]);
        assert_eq!(
            f.i.author("main"),
            format!("Test <test@example.com> {date}")
        );
        assert_eq!(r.tree_of("main"), r.tree_of(&f.tip));
    }

    #[test]
    fn it_ends_on_the_destination_with_the_review_gone() {
        let f = set_up();
        let r = f.i.repo();
        let out = f.i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert_eq!(r.git(&["symbolic-ref", "HEAD"]), "refs/heads/main");
        assert_eq!(r.short_status(), Vec::<String>::new());
        assert_eq!(f.i.list(), "no reviews");
        assert_eq!(r.git(&["branch", "--list", "feature", "curate/*"]), "");
        assert!(
            out.contains(&format!("'feature' (was {})", &f.tip[..8])),
            "{out}"
        );
    }

    #[test]
    fn adopted_commits_are_signed_when_commits_are() {
        let f = set_up();
        let r = f.i.repo();
        r.fake_gpg();
        r.git(&["config", "commit.gpgsign", "true"]);
        f.i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert!(r.signed("main"));
        assert!(r.signed("main~1"));
    }

    #[test]
    fn not_adopting_keeps_the_commits_as_they_are() {
        let f = set_up();
        f.i.integrate(&["--into", "main", "--no-adopt", "genie"]);
        assert_eq!(f.i.repo().git(&["rev-parse", "main"]), f.tip);
    }

    #[test]
    fn a_new_branch_starts_from_the_base() {
        let f = set_up();
        let r = f.i.repo();
        f.i.integrate(&["--into", "mine", "--adopt", "genie@bottle.host"]);
        assert_eq!(r.log("mine"), ["Add c", "Add b", "base"]);
        assert_eq!(r.git(&["rev-parse", "main"]), f.i.base);
    }

    #[test]
    fn off_a_terminal_every_author_has_to_be_named() {
        let f = set_up();
        let err = f.i.refused(&["--into", "main"]);
        assert!(err.contains("genie <genie@bottle.host> (2)"), "{err}");
        assert!(err.contains("--adopt <author>"), "{err}");
    }

    #[test]
    fn an_author_nobody_is_is_refused() {
        let f = set_up();
        let err = f.i.refused(&["--into", "main", "--adopt", "bob"]);
        assert!(err.contains("none of these commits is by \"bob\""), "{err}");
    }

    #[test]
    fn another_reviews_clean_line_is_refused_whatever_it_is_called() {
        let f = set_up();
        let r = f.i.repo();
        r.curate(&["write"]);
        r.git(&["switch", "-q", "-c", "other", &f.i.base]);
        r.curate(&["start", "--from", &f.i.base, "--clean", "other-clean"]);
        r.git(&["switch", "-q", "feature"]);
        r.curate(&["read"]);
        let err = f.i.refused(&["--into", "other-clean", "--adopt", "genie"]);
        assert!(err.contains("other-clean belongs to a review"), "{err}");
    }

    #[test]
    fn a_branch_without_the_base_is_refused() {
        let f = set_up();
        let r = f.i.repo();
        let tree = r.tree_of(&f.i.base);
        let unrelated = r.git(&["commit-tree", &tree, "-m", "unrelated"]);
        r.git(&["update-ref", "refs/heads/elsewhere", &unrelated]);
        let err = f.i.refused(&["--into", "elsewhere", "--adopt", "genie"]);
        assert!(
            err.contains("cannot be fast-forwarded to this, nor replayed onto"),
            "{err}"
        );
    }

    #[test]
    fn on_a_terminal_one_author_is_one_enter() {
        let f = set_up();
        let r = f.i.repo();
        let out =
            f.i.t
                .on_a_terminal(&["integrate"], &["\r", "g", "\r", "mine", "\r"]);
        assert!(
            out.contains("2 commit(s) by genie <genie@bottle.host> are not yours"),
            "{out}"
        );
        // Which ones, to judge.
        assert!(out.contains(&format!("{}  Add c", &f.tip[..8])), "{out}");
        assert!(out.contains(&format!("{}  Add b", &f.first[..8])), "{out}");
        assert!(out.contains("<new branch…>"), "{out}");
        assert_eq!(r.git(&["log", "-1", "--format=%an", "mine"]), "Test");
        assert_eq!(r.git(&["symbolic-ref", "HEAD"]), "refs/heads/mine");
    }

    #[test]
    fn on_a_terminal_only_branches_it_fast_forwards_or_replays_onto_are_offered() {
        let f = set_up();
        let r = f.i.repo();
        let base = &f.i.base;
        let tree = r.tree_of(base);
        r.git(&["branch", "behind", base]);
        let moved = r.git(&["commit-tree", &tree, "-p", base, "-m", "moved"]);
        r.git(&["branch", "moved", &moved]);
        let unrelated = r.git(&["commit-tree", &tree, "-m", "unrelated"]);
        r.git(&["branch", "unrelated", &unrelated]);
        let out = f.i.t.on_a_terminal(&["integrate"], &["\r", "q"]);
        assert!(out.contains("behind"), "{out}");
        assert!(out.contains("replays onto it"), "{out}");
        assert!(!out.contains("unrelated"), "{out}");
    }

    #[test]
    fn on_a_terminal_main_is_the_best_guess() {
        let f = set_up();
        let out = f.i.t.on_a_terminal(&["integrate"], &["\r", "\r"]);
        assert!(out.contains("best guess"), "{out}");
        assert_eq!(f.i.repo().log("main"), ["Add c", "Add b", "base"]);
    }

    #[test]
    fn on_a_terminal_a_branch_the_base_is_only_on_is_where_it_starts() {
        let f = set_up();
        let r = f.i.repo();
        let base = &f.i.base;
        // main without the base, so what's left there is the only guess.
        let tree = r.tree_of(base);
        let elsewhere = r.git(&["commit-tree", &tree, "-m", "elsewhere"]);
        r.git(&["branch", "stacked-on", base]);
        r.git(&["update-ref", "refs/heads/main", &elsewhere]);
        let out = f.i.t.on_a_terminal(&["integrate"], &["\r", "\r"]);
        assert!(out.contains("best guess"), "{out}");
        assert_eq!(r.log("stacked-on"), ["Add c", "Add b", "base"]);
    }
}

/// Jane, then genie, then Jane again: only genie is adopted.
mod several_authors {
    use super::*;

    struct Fixture {
        i: Integrating,
        jane1: String,
        genie: String,
        jane2: String,
    }

    fn set_up() -> Fixture {
        let i = Integrating::new();
        let jane1 = i.commit("Jane's first", &[("b.txt", "B\n")], JANE);
        let genie = i.commit("genie's", &[("c.txt", "C\n")], GENIE);
        let jane2 = i.commit("Jane's second", &[("d.txt", "D\n")], JANE);
        i.review_all();
        Fixture {
            i,
            jane1,
            genie,
            jane2,
        }
    }

    #[test]
    fn every_author_has_to_be_decided_on() {
        let f = set_up();
        let err = f.i.refused(&["--into", "main", "--adopt", "genie"]);
        assert!(err.contains("Not yet: Jane <jane@example.com>"), "{err}");
    }

    #[test]
    fn below_the_first_adopted_nothing_changes_and_above_it_authors_stay() {
        let f = set_up();
        let r = f.i.repo();
        let out =
            f.i.integrate(&["--into", "main", "--adopt", "genie", "--no-adopt", "Jane"]);
        assert!(out.contains("integrated 3 commit(s)"), "{out}");
        assert!(out.contains("adopted 1 of them as yours"), "{out}");
        assert_eq!(r.git(&["rev-parse", "main~2"]), f.jane1);
        assert_eq!(r.git(&["log", "-1", "--format=%an", "main~1"]), "Test");
        assert_eq!(r.git(&["log", "-1", "--format=%an", "main"]), "Jane");
        assert_ne!(r.git(&["rev-parse", "main"]), f.jane2);
    }

    #[test]
    fn on_a_terminal_each_author_is_ticked_or_not() {
        let f = set_up();
        let r = f.i.repo();
        // The list is ordered newest first, Jane and then genie. Tick genie only, and enter
        // from the last row.
        let out =
            f.i.t
                .on_a_terminal(&["integrate"], &["j", " ", "\r", "/", "main", "\r", "\r"]);
        assert!(
            out.contains(&format!("{}  genie's", &f.genie[..8])),
            "{out}"
        );
        assert_eq!(r.git(&["log", "-1", "--format=%an", "main~1"]), "Test");
        assert_eq!(r.git(&["log", "-1", "--format=%an", "main"]), "Jane");
    }
}

/// Yours as author, but committed by genie, as its rebase of your branch leaves them.
mod committed_by_others {
    use super::*;

    const REBASED_BY_GENIE: &[(&str, &str)] = &[
        ("GIT_COMMITTER_NAME", "genie"),
        ("GIT_COMMITTER_EMAIL", "genie@bottle.host"),
        ("GIT_AUTHOR_DATE", "2026-01-02T03:04:05+00:00"),
    ];

    struct Fixture {
        i: Integrating,
        tip: String,
    }

    fn set_up() -> Fixture {
        let i = Integrating::new();
        i.commit("Add b", &[("b.txt", "B\n")], REBASED_BY_GENIE);
        let tip = i.commit("Add c", &[("c.txt", "C\n")], REBASED_BY_GENIE);
        i.review_all();
        Fixture { i, tip }
    }

    fn committer(r: &Repo, rev: &str) -> String {
        r.git(&["log", "-1", "--format=%cn <%ce>", rev])
    }

    #[test]
    fn they_arent_yours_though_you_wrote_them() {
        let f = set_up();
        let err = f.i.refused(&["--into", "main"]);
        assert!(err.contains("genie <genie@bottle.host> (2)"), "{err}");
        assert!(
            err.contains(&format!(
                "{}  Add c  (you wrote it, they committed it)",
                &f.tip[..8]
            )),
            "{err}"
        );
    }

    #[test]
    fn adopting_them_makes_you_their_committer_with_your_dates_kept() {
        let f = set_up();
        let r = f.i.repo();
        let out = f.i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert!(out.contains("adopted 2 of them as yours"), "{out}");
        assert_eq!(r.log("main"), ["Add c", "Add b", "base"]);
        assert_eq!(committer(r, "main"), "Test <test@example.com>");
        assert_eq!(committer(r, "main~1"), "Test <test@example.com>");
        assert_eq!(f.i.author("main"), f.i.author(&f.tip));
        assert_ne!(r.git(&["rev-parse", "main"]), f.tip);
        assert_eq!(r.tree_of("main"), r.tree_of(&f.tip));
    }

    #[test]
    fn not_adopting_them_keeps_them_as_they_are() {
        let f = set_up();
        f.i.integrate(&["--into", "main", "--no-adopt", "genie"]);
        assert_eq!(f.i.repo().git(&["rev-parse", "main"]), f.tip);
    }

    #[test]
    fn on_a_terminal_its_one_enter_as_for_an_author() {
        let f = set_up();
        let r = f.i.repo();
        let out =
            f.i.t
                .on_a_terminal(&["integrate"], &["\r", "g", "\r", "mine", "\r"]);
        assert!(
            out.contains("2 commit(s) by genie <genie@bottle.host> are not yours"),
            "{out}"
        );
        assert!(out.contains("Keep them as they are"), "{out}");
        assert_eq!(committer(r, "mine"), "Test <test@example.com>");
    }
}

mod unfinished {
    use super::*;

    fn set_up() -> Integrating {
        let i = Integrating::new();
        i.commit("Add b", &[("b.txt", "B\n")], &[]);
        i.commit("Add c", &[("c.txt", "C\n")], &[]);
        i
    }

    #[test]
    fn anything_unreviewed_is_refused() {
        let i = set_up();
        i.t.start(&i.base);
        i.repo().curate(&["read"]);
        i.repo().git(&["add", "b.txt"]);
        let err = i.refused(&["--into", "main"]);
        assert!(
            err.contains("1 file(s) still unreviewed:\n  c.txt"),
            "{err}"
        );
    }

    /// Whoever writes the working line has not seen it.
    #[test]
    fn an_uncommitted_change_is_refused_even_when_approved() {
        let i = set_up();
        i.review_all();
        i.repo().write("c.txt", "changed by hand\n");
        i.repo().git(&["add", "c.txt"]);
        let err = i.refused(&["--into", "main"]);
        assert!(err.contains("not committed on 'feature'"), "{err}");
        assert!(err.contains("c.txt"), "{err}");
    }

    #[test]
    fn your_own_commits_need_no_question() {
        let i = set_up();
        i.review_all();
        let tip = i.repo().git(&["rev-parse", "feature"]);
        i.integrate(&["--into", "main"]);
        assert_eq!(i.repo().git(&["rev-parse", "main"]), tip);
    }
}

/// A history curated on the clean line ships instead of the working one.
mod curated {
    use super::*;

    fn set_up() -> Integrating {
        let i = Integrating::new();
        i.commit("wip", &[("b.txt", "B\n")], GENIE);
        i.commit("more wip", &[("c.txt", "C\n")], GENIE);
        i.t.start(&i.base);
        i.repo().curate(&["read"]);
        i.repo().git(&["add", "b.txt"]);
        i.repo().git(&["commit", "-q", "-m", "Add b"]);
        i
    }

    #[test]
    fn the_clean_line_ships_when_it_has_everything() {
        let i = set_up();
        let r = i.repo();
        r.git(&["add", "c.txt"]);
        r.git(&["commit", "-q", "-m", "Add c"]);
        i.integrate(&["--into", "main"]);
        assert_eq!(r.log("main"), ["Add c", "Add b", "base"]);
        assert_eq!(r.git(&["branch", "--list", "feature", "curate/*"]), "");
    }

    #[test]
    fn a_clean_line_with_only_some_of_it_is_refused() {
        let i = set_up();
        // Approved, not committed.
        i.repo().git(&["add", "c.txt"]);
        let err = i.refused(&["--into", "main"]);
        assert!(err.contains("not all of what you approved"), "{err}");
    }
}

mod refusals {
    use super::*;

    #[test]
    fn a_working_line_still_at_the_base_has_nothing_to_integrate() {
        let i = Integrating::new();
        i.review_all();
        let err = i.refused(&["--into", "main"]);
        assert!(err.contains("nothing to integrate"), "{err}");
    }

    #[test]
    fn a_flag_with_no_value_is_refused() {
        let i = Integrating::new();
        i.review_all();
        let err = i.refused(&["--into"]);
        assert!(err.contains("--into needs the branch to ship to"), "{err}");
    }

    /// Moving it would leave that worktree's index and files behind.
    #[test]
    fn a_branch_checked_out_in_another_worktree_is_refused() {
        let i = Integrating::new();
        i.commit("Add b", &[("b.txt", "B\n")], &[]);
        i.review_all();
        let other = i.t.tmp().join("other");
        i.repo()
            .git(&["worktree", "add", "-q", other.to_str().unwrap(), "main"]);
        let err = i.refused(&["--into", "main"]);
        assert!(err.contains("checked out in another worktree"), "{err}");
    }

    #[test]
    fn with_no_review_there_is_nothing_to_integrate() {
        let i = Integrating::new();
        let err = i.refused(&[]);
        assert!(err.contains("no review here to integrate"), "{err}");
    }

    #[test]
    fn an_author_cannot_be_both_adopted_and_kept() {
        let i = Integrating::new();
        i.commit("Add b", &[("b.txt", "B\n")], GENIE);
        i.review_all();
        let err = i.refused(&["--into", "main", "--adopt", "genie", "--no-adopt", "genie"]);
        assert!(err.contains("cannot be both adopted and not"), "{err}");
    }

    #[test]
    fn a_name_two_authors_share_has_to_be_an_email() {
        let i = Integrating::new();
        i.commit("Add b", &[("b.txt", "B\n")], GENIE);
        let mut other = GENIE.to_vec();
        other.push(("GIT_AUTHOR_EMAIL", "other@x"));
        i.commit("Add c", &[("c.txt", "C\n")], &other);
        i.review_all();
        let said = i.refused(&["--into", "main", "--adopt", "genie"]);
        assert!(said.contains("could be any of"), "{said}");
        assert!(said.contains("use the email"), "{said}");
    }
}

mod missing {
    use super::*;

    fn set_up() -> Integrating {
        let i = Integrating::new();
        i.commit("Add b", &[("b.txt", "B\n")], &[]);
        i.review_all();
        i.repo().curate(&["write"]);
        i
    }

    #[test]
    fn a_clean_line_deleted_by_hand_is_refused() {
        let i = set_up();
        i.repo().git(&["branch", "-D", "curate/feature"]);
        let err = i.refused(&["--into", "main"]);
        assert!(err.contains("a line of this review is missing"), "{err}");
    }
}

/// The setUp of Copied: feature-1 reviewed, then rebased into feature-2 with more on top, its
/// review copied from feature-1's.
fn copied_set_up() -> Integrating {
    let i = Integrating::new();
    i.repo().git(&["branch", "-m", "feature-1"]);
    i.commit("Add b", &[("b.txt", "B\n")], GENIE);
    i.review_all();
    i.repo().curate(&["write"]);
    next_version(
        &i,
        "feature-2",
        &[("b.txt", "B\n"), ("c.txt", "C\n")],
        "feature-1",
    );
    i
}

fn next_version(i: &Integrating, name: &str, files: &[(&str, &str)], copying: &str) {
    i.repo().git(&["switch", "-q", "-c", name, &i.base]);
    i.commit(&format!("squashed into {name}"), files, GENIE);
    i.repo().curate(&["read", "--copy", copying]).ok();
    i.repo().git(&["add", "-A"]);
}

fn copied_branches(i: &Integrating) -> String {
    i.repo().git(&["branch", "--list", "feature*", "curate/*"])
}

/// Copied's tests, with `$set_up` making the `Integrating` they start from, for the reviews
/// that copying sets up to hold for deleting_upstream's too.
macro_rules! copied_tests {
    ($set_up:expr) => {
        fn i() -> Integrating {
            $set_up
        }

        #[test]
        fn integrating_the_copy_ends_the_review_it_came_from() {
            let i = i();
            let out = i.integrate(&["--into", "main", "--adopt", "genie"]);
            assert_eq!(i.list(), "no reviews");
            assert_eq!(copied_branches(&i), "");
            assert!(
                out.contains("so is the review of 'feature-1' it was copied from"),
                "{out}"
            );
        }

        #[test]
        fn and_every_review_before_that() {
            let i = i();
            i.repo().curate(&["write"]);
            next_version(
                &i,
                "feature-3",
                &[("b.txt", "B\n"), ("c.txt", "C\n"), ("d.txt", "D\n")],
                "feature-2",
            );
            let out = i.integrate(&["--into", "main", "--adopt", "genie"]);
            assert_eq!(i.list(), "no reviews");
            assert_eq!(copied_branches(&i), "");
            assert!(out.contains("'feature-2' it was copied from"), "{out}");
            assert!(out.contains("'feature-1' it was copied from"), "{out}");
        }

        #[test]
        fn one_dropped_by_hand_already_is_simply_not_there() {
            let i = i();
            i.repo().curate(&["drop", "feature-1"]);
            i.integrate(&["--into", "main", "--adopt", "genie"]);
            assert_eq!(i.list(), "no reviews");
        }

        #[test]
        fn reviews_that_are_not_earlier_versions_are_left_alone() {
            let i = i();
            let r = i.repo();
            r.curate(&["write"]);
            r.git(&["switch", "-q", "-c", "unrelated", &i.base]);
            i.commit("Something else", &[("e.txt", "E\n")], &[]);
            i.t.start(&i.base);
            r.git(&["switch", "-q", "feature-2"]);
            r.curate(&["read"]);
            i.integrate(&["--into", "main", "--adopt", "genie"]);
            assert!(r.curate(&["list"]).stdout.contains("unrelated"));
            assert!(copied_branches(&i).contains("curate/unrelated"));
        }

        /// Dropped by hand, then reviewed again. Same branch, same clean line name, and nothing
        /// to do with the copy.
        #[test]
        fn a_review_started_since_on_the_same_branch_is_not_an_earlier_one() {
            let i = i();
            let r = i.repo();
            r.curate(&["write"]);
            r.curate(&["drop", "feature-1"]);
            r.git(&["switch", "-q", "feature-1"]);
            i.commit("New work", &[("n.txt", "N\n")], GENIE);
            i.t.start(&i.base);
            r.git(&["switch", "-q", "feature-2"]);
            r.curate(&["read"]);
            i.integrate(&["--into", "main", "--adopt", "genie"]);
            assert!(r.curate(&["list"]).stdout.contains("feature-1"));
            assert_eq!(
                r.git(&["log", "-1", "--format=%s", "feature-1"]),
                "New work"
            );
        }

        #[test]
        fn dropping_a_copy_leaves_the_review_it_came_from() {
            let i = i();
            i.repo().curate(&["write"]);
            i.repo().curate(&["drop", "feature-2"]);
            assert!(i.repo().curate(&["list"]).stdout.contains("feature-1"));
        }
    };
}

/// feature-1 reviewed, then rebased into feature-2 and feature-3 with more on top each time,
/// each review copied from the one before.
mod copied {
    use super::*;

    copied_tests!(copied_set_up());
}

/// feature reviewed, then more pushed on a branch on top of it, the review transferred there,
/// and that integrated back into feature.
mod copied_on_top {
    use super::*;

    fn set_up() -> Integrating {
        let i = Integrating::new();
        let r = i.repo();
        i.commit("Add b", &[("b.txt", "B\n")], GENIE);
        i.review_all();
        r.curate(&["write"]);
        r.git(&["switch", "-q", "-c", "on-top"]);
        i.commit("Add c", &[("c.txt", "C\n")], GENIE);
        r.curate(&["read", "--copy", "feature"]).ok();
        r.git(&["add", "-A"]);
        i
    }

    #[test]
    fn the_branch_it_came_from_is_kept_and_takes_it() {
        let i = set_up();
        let r = i.repo();
        let result = r
            .curate(&["integrate", "--into", "feature", "--adopt", "genie"])
            .ok();
        assert_eq!(r.git(&["symbolic-ref", "HEAD"]), "refs/heads/feature");
        assert_eq!(r.git(&["log", "-1", "--format=%s", "feature"]), "Add c");
        assert_eq!(r.git(&["branch", "--list", "on-top", "curate/*"]), "");
        assert_eq!(i.list(), "no reviews");
        assert_eq!(result.stderr, "");
    }
}

/// genie's two commits reviewed on feature. main moved on since, by a commit of its own.
mod replaying {
    use super::*;

    struct Fixture {
        i: Integrating,
        first: String,
        tip: String,
        moved: String,
    }

    fn set_up() -> Fixture {
        let i = Integrating::new();
        let first = i.commit("Add b", &[("b.txt", "B\n")], GENIE);
        let tip = i.commit("Add c", &[("c.txt", "C\n")], GENIE);
        i.review_all();
        let moved = move_main(&i, &[("x.txt", "X\n")], "Elsewhere");
        Fixture {
            i,
            first,
            tip,
            moved,
        }
    }

    /// A commit on main, made without touching the files or HEAD of the review.
    fn move_main(i: &Integrating, files: &[(&str, &str)], message: &str) -> String {
        let r = i.repo();
        let index: PathBuf = r.path.join(".git/other-index");
        let env = [("GIT_INDEX_FILE", index.to_str().unwrap())];
        r.git_env(&["read-tree", "main"], &env);
        for (path, text) in files {
            let info = format!("100644,{},{path}", r.blob(text));
            r.git_env(&["update-index", "--add", "--cacheinfo", &info], &env);
        }
        let tree = r.git_env(&["write-tree"], &env);
        let commit = r.git(&["commit-tree", &tree, "-p", "main", "-m", message]);
        r.git(&["update-ref", "refs/heads/main", &commit]);
        commit
    }

    #[test]
    fn off_a_terminal_it_takes_replay_to_replay() {
        let f = set_up();
        let err = f.i.refused(&["--into", "main", "--adopt", "genie"]);
        assert!(
            err.contains("main' has moved on by 1 commit(s) since this review's base"),
            "{err}"
        );
        assert!(err.contains("--replay"), "{err}");
    }

    #[test]
    fn replayed_onto_main_with_what_it_had_and_adopted() {
        let f = set_up();
        let r = f.i.repo();
        let out =
            f.i.integrate(&["--into", "main", "--adopt", "genie", "--replay"]);
        assert_eq!(r.log("main"), ["Add c", "Add b", "Elsewhere", "base"]);
        assert_eq!(r.git(&["rev-parse", "main~2"]), f.moved);
        let date = r.git(&["log", "-1", "--format=%aI", &f.tip]);
        assert_eq!(
            f.i.author("main"),
            format!("Test <test@example.com> {date}")
        );
        let listed = r.git(&["ls-tree", "--name-only", "main"]);
        let mut names: Vec<&str> = listed.split_whitespace().collect();
        names.sort();
        assert_eq!(names, ["a.txt", "b.txt", "c.txt", "x.txt"]);
        assert!(out.contains("replayed onto it"), "{out}");
        assert!(out.contains("untested"), "{out}");
    }

    #[test]
    fn your_files_become_the_destinations() {
        let f = set_up();
        let r = f.i.repo();
        f.i.integrate(&["--into", "main", "--no-adopt", "genie", "--replay"]);
        assert_eq!(r.git(&["symbolic-ref", "HEAD"]), "refs/heads/main");
        assert_eq!(r.read("x.txt"), "X\n");
        assert_eq!(r.short_status(), Vec::<String>::new());
        assert_eq!(f.i.author("main"), f.i.author(&f.tip));
        assert_eq!(f.i.list(), "no reviews");
    }

    /// As when one branch's commits were integrated, rewritten, before another that has them.
    #[test]
    fn a_commit_main_has_already_is_dropped() {
        let f = set_up();
        move_main(&f.i, &[("b.txt", "B\n")], "Add b, adopted");
        let out =
            f.i.integrate(&["--into", "main", "--adopt", "genie", "--replay"]);
        assert_eq!(
            f.i.repo().log("main"),
            ["Add c", "Add b, adopted", "Elsewhere", "base"]
        );
        assert!(out.contains("integrated 1 commit(s)"), "{out}");
        assert!(
            out.contains(&format!(
                "1 more had nothing left to do there, so were dropped: {}",
                &f.first[..8]
            )),
            "{out}"
        );
    }

    #[test]
    fn a_conflict_changes_nothing() {
        let f = set_up();
        move_main(&f.i, &[("c.txt", "not C\n")], "Elsewhere");
        let err =
            f.i.refused(&["--into", "main", "--adopt", "genie", "--replay"]);
        assert!(
            err.contains(&format!(
                "replaying {} conflicts, in:\n  c.txt",
                &f.tip[..8]
            )),
            "{err}"
        );
        assert!(f.i.repo().curate(&["list"]).stdout.contains("feature"));
        assert_eq!(f.i.repo().read("c.txt"), "C\n");
    }

    #[test]
    fn on_a_terminal_it_asks_first() {
        let f = set_up();
        let out = f.i.t.on_a_terminal(
            &["integrate", "--into", "main", "--adopt", "genie"],
            &["\r"],
        );
        assert!(out.contains("Replay the commits onto it"), "{out}");
        assert_eq!(
            f.i.repo().log("main"),
            ["Add c", "Add b", "Elsewhere", "base"]
        );
    }

    #[test]
    fn on_a_terminal_main_is_the_guess_when_the_base_is_on_origins() {
        let f = set_up();
        let r = f.i.repo();
        r.git(&["update-ref", "refs/remotes/origin/main", &f.i.base]);
        let out =
            f.i.t
                .on_a_terminal(&["integrate", "--adopt", "genie"], &["\r"]);
        assert!(out.contains("replays onto it, best guess"), "{out}");
        assert_eq!(r.log("main"), ["Add c", "Add b", "Elsewhere", "base"]);
    }

    #[test]
    fn on_a_terminal_picking_it_from_the_list_is_the_say_so() {
        let f = set_up();
        // It starts there, past wip, which is at the base.
        let out =
            f.i.t
                .on_a_terminal(&["integrate", "--adopt", "genie"], &["\r"]);
        assert!(out.contains("replays onto it, best guess"), "{out}");
        assert!(!out.contains("Replay the commits onto it"), "{out}");
        assert_eq!(
            f.i.repo().log("main"),
            ["Add c", "Add b", "Elsewhere", "base"]
        );
    }
}

/// feature-1's review copied into feature-2's, each tracking a branch of a remote.
mod deleting_upstream {
    use super::*;

    fn set_up() -> (Integrating, PathBuf) {
        let i = copied_set_up();
        let remote = i.t.tmp().join("remote.git");
        bare(&remote);
        i.repo()
            .git(&["remote", "add", "up", remote.to_str().unwrap()]);
        for name in ["feature-1", "feature-2"] {
            i.repo()
                .git(&["push", "-q", "-u", "up", &format!("{name}:genie/{name}")]);
        }
        (i, remote)
    }

    // Deleting upstreams mustn't change what integrating a copy does, so Copied's tests run here
    // too.
    copied_tests!(set_up().0);

    #[test]
    fn each_ended_reviews_upstream_is_deleted_where_the_remote_says_to() {
        let (i, remote) = set_up();
        i.repo().git(&["config", "remote.up.curateDelete", "true"]);
        let out = i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert_eq!(branches_of(&remote), "");
        assert!(out.contains("Deleted genie/feature-2 from up."), "{out}");
        assert!(out.contains("Deleted genie/feature-1 from up."), "{out}");
    }

    #[test]
    fn not_where_it_doesnt() {
        let (i, remote) = set_up();
        let out = i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert_eq!(branches_of(&remote), "genie/feature-1\ngenie/feature-2");
        assert!(!out.contains("Deleted"), "{out}");
    }

    #[test]
    fn a_refused_delete_is_said_and_the_integrate_stands() {
        let (i, remote) = set_up();
        i.repo().git(&["config", "remote.up.curateDelete", "true"]);
        run(
            command("git")
                .arg("-C")
                .arg(&remote)
                .args(["config", "receive.denyDeletes", "true"]),
            None,
        )
        .ok();
        let out = i.integrate(&["--into", "main", "--adopt", "genie"]);
        assert!(
            out.contains(
                "Kept genie/feature-2 on up: it refused the delete. The integrate stands."
            ),
            "{out}"
        );
        assert_eq!(i.list(), "no reviews");
    }
}

/// Two remotes' `genie/x`, two threads' notes. a's is read here as genie/x, then b's as
/// genie/x@up/b. Each remote says to delete what's integrated.
mod two_remotes_one_name {
    use super::*;

    struct Fixture {
        t: Case,
        base: String,
        remotes: Vec<(&'static str, PathBuf)>,
    }

    fn set_up() -> Fixture {
        let t = Case::new();
        let r = &t.repo;
        r.write("a.txt", "a\n");
        let base = r.commit_all("base");
        r.git(&["branch", "main"]);
        let mut remotes = Vec::new();
        for name in ["a", "b"] {
            let path = t.tmp().join(format!("{name}.git"));
            bare(&path);
            r.git(&[
                "remote",
                "add",
                &format!("up/{name}"),
                path.to_str().unwrap(),
            ]);
            r.git(&["config", &format!("remote.up/{name}.curateDelete"), "true"]);
            r.git(&["switch", "-q", "-c", &format!("{name}-work"), &base]);
            r.write(&format!("{name}.txt"), &format!("{name}'s\n"));
            r.git(&["add", &format!("{name}.txt")]);
            r.git_env(&["commit", "-q", "-m", &format!("{name}'s note")], GENIE);
            r.git(&[
                "push",
                "-q",
                &format!("up/{name}"),
                &format!("{name}-work:genie/x"),
            ]);
            remotes.push((name, path));
        }
        r.git(&["switch", "-q", "main"]);
        for name in ["a", "b"] {
            r.git(&["branch", "-q", "-D", &format!("{name}-work")]);
        }
        r.git(&["fetch", "-q", "--all"]);
        Fixture { t, base, remotes }
    }

    /// Both under review at once, which is when the names collide.
    #[test]
    fn each_is_integrated_and_deleted_from_its_own_remote() {
        let f = set_up();
        let r = &f.t.repo;
        for (name, local) in [("a", "genie/x"), ("b", "genie/x@up/b")] {
            r.curate(&["review", &format!("up/{name}/genie/x"), "--from", &f.base])
                .ok();
            assert_eq!(r.status_fields()["working"], format!("refs/heads/{local}"));
        }
        for (name, local) in [("b", "genie/x@up/b"), ("a", "genie/x")] {
            r.curate(&["review", local]).ok();
            r.git(&["add", "-A"]);
            let result = r
                .curate(&[
                    "integrate",
                    "--into",
                    "main",
                    "--no-adopt",
                    "genie",
                    "--replay",
                ])
                .ok();
            assert!(
                result
                    .stdout
                    .contains(&format!("Deleted genie/x from up/{name}.")),
                "{}",
                result.stdout
            );
            let path = &f.remotes.iter().find(|(n, _)| *n == name).unwrap().1;
            assert_eq!(branches_of(path), "");
        }
        assert_eq!(r.read("a.txt") + &r.read("b.txt"), "a's\nb's\n");
    }
}
