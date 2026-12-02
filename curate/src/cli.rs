//! What you can type, and what happens when you do.

use crate::error::{Refused, Result};
use crate::hooks;
use crate::modes::{NO_REVIEW, switch_mode};
use crate::start;
use crate::state::named;
use crate::state::{Repo, STATE_VERSION, VERSION};
use crate::timing;
use crate::ui::interactive;
use crate::{base, commands, fixup, gitverb, integrate, review, transfer};

pub const HELP: &str = include_str!("help.txt");

/// Every verb you can type. dispatch refuses anything else, so a verb has to be here, and so in
/// HELP (see the tests), before it can be typed.
const VERBS: &[&str] = &[
    "start",
    "read",
    "review",
    "write",
    "git",
    "switch",
    "status",
    "fixup",
    "resolve",
    "transfer",
    "update-base",
    "integrate",
    "list",
    "drop",
];

/// Verbs for git to call, not you, and so not in HELP. There's one, `hook`.
const INTERNAL: &[&str] = &["hook"];

/// Run one command, and say what its exit code is.
pub fn run(args: &[String]) -> i32 {
    let verb = args.first().map(String::as_str);
    if matches!(verb, Some("-h" | "--help" | "help")) {
        say!("{HELP}");
        return 0;
    }
    if matches!(verb, Some("-V" | "--version" | "version")) {
        say!("curate {VERSION} (state version {STATE_VERSION})");
        return 0;
    }
    let repo = match Repo::new() {
        Ok(repo) => repo,
        Err(_) if args.is_empty() => {
            // Nothing here to say anything about. Say only that.
            say!("curate only works inside a git repository. Run it in one.");
            return 0;
        }
        Err(error) => {
            eprintln!("curate: {error}");
            return 1;
        }
    };
    timing::log_into(repo.state.clone());
    // Hooks run on every `git add`, and have one job each. They stay quiet rather than print, and
    // don't re-anchor.
    if verb.is_some_and(|verb| INTERNAL.contains(&verb)) {
        return match hooks::hook(&repo, &args[1..]) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("curate: {error}");
                1
            }
        };
    }
    match prepare(&repo).and_then(|()| dispatch(&repo, args)) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("curate: {error}");
            1
        }
    }
}

/// What every command does before its own work.
fn prepare(repo: &Repo) -> Result<()> {
    repo.check_state_version()?;
    // Hooks hold an absolute path to this program, which a rename or a move invalidates.
    // Rewriting them whenever they're wrong costs a few reads and means a stale one never outlives
    // the next command.
    if repo.state.is_dir() {
        hooks::install(repo, true)?;
    }
    // Re-anchor on HEAD, here and only here. Whatever git did since the last command, every
    // command starts from where HEAD actually is, and from then on says what it changes.
    repo.recover()
}

fn dispatch(repo: &Repo, args: &[String]) -> Result<i32> {
    let Some((verb, rest)) = args.split_first() else {
        // Bare `curate` answers "where am I?" if there's an answer, and explains itself if not.
        if repo.session().is_none() {
            say!("{HELP}");
            say!("\nNo review in this repository yet. `curate start --from <base>` begins one.");
            return Ok(0);
        }
        return commands::status(repo, &[]);
    };
    if !VERBS.contains(&verb.as_str()) {
        return Err(no_such_command(verb));
    }
    match verb.as_str() {
        "write" | "read" | "switch" => {
            if let Some(extra) = rest.first()
                && verb != "read"
            {
                return Err(Refused(format!("unexpected argument: {extra}")));
            }
            // `curate read` is the mode the code calls "review" (state::shown).
            let to = match verb.as_str() {
                "write" => "write",
                "read" => "review",
                _ if repo.mode() == "review" => "write",
                _ => "review",
            };
            if let Some(first) = rest.first() {
                // `read --copy <branch>` says how to begin a review, so it only makes sense
                // where there's none to switch into.
                if repo.session().is_some() {
                    return Err(Refused(format!(
                        "{first} begins a review, and this branch already has one"
                    )));
                }
                start::start(repo, rest)?;
                return switch_mode(repo, to);
            }
            if repo.session().is_none() {
                // Nothing to switch into, but something to offer.
                repo.require_consistent()?;
                if !interactive() {
                    return Err(Refused(NO_REVIEW.into()));
                }
                say!(
                    "No review on {}; choose a branch to start one.",
                    named(&repo.head())
                );
                start::start(repo, &[])?;
            }
            switch_mode(repo, to)
        }
        "status" => commands::status(repo, rest),
        "list" => commands::list(repo, rest),
        "drop" => commands::drop(repo, rest),
        "start" => start::start(repo, rest),
        "review" => review::review(repo, rest),
        "transfer" => transfer::transfer(repo, rest),
        "update-base" => base::update_base(repo, rest),
        "git" => gitverb::git(repo, rest),
        "fixup" => fixup::fixup(repo, rest),
        "resolve" => fixup::resolve(repo, rest),
        "integrate" => integrate::integrate(repo, rest),
        other => Err(no_such_command(other)),
    }
}

fn no_such_command(verb: &str) -> Refused {
    Refused(format!(
        "no such command: {verb}. `curate --help` lists them."
    ))
}

#[cfg(test)]
mod tests {
    //! That `curate --help` and the verbs dispatch takes still agree.

    use super::{HELP, INTERNAL, VERBS};

    /// The verbs HELP lists, as `  curate VERB` at the start of a line.
    fn listed() -> Vec<&'static str> {
        HELP.lines()
            .filter_map(|line| line.strip_prefix("  curate "))
            .filter_map(|rest| rest.split_whitespace().next())
            .collect()
    }

    #[test]
    fn every_verb_you_can_type_is_documented() {
        let listed = listed();
        for verb in VERBS {
            assert!(listed.contains(verb), "{verb} isn't in HELP");
        }
    }

    #[test]
    fn and_nothing_is_documented_that_does_not_exist() {
        let extra: Vec<_> = listed()
            .into_iter()
            .filter(|verb| !VERBS.contains(verb))
            .collect();
        assert!(extra.is_empty(), "{extra:?}");
    }

    /// `hook` is git's to call, not yours.
    #[test]
    fn internal_verbs_are_not_advertised() {
        for verb in INTERNAL {
            assert!(!HELP.contains(&format!("curate {verb}")), "{verb}");
        }
    }
}
