//! What you can type, and what happens when you do.

use crate::args::{Args, Flag};
use crate::error::{Refused, Result};
use crate::hooks;
use crate::modes::{NO_REVIEW, switch_mode};
use crate::start;
use crate::state::{Mode, named};
use crate::state::{Repo, STATE_VERSION, VERSION};
use crate::timing;
use crate::ui::interactive;
use crate::{base, commands, fixup, gitverb, integrate, review, transfer};

pub const HELP: &str = include_str!("help.txt");

/// The verbs you can type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    Start,
    Read,
    Review,
    Write,
    Git,
    Switch,
    Status,
    Fixup,
    Resolve,
    Transfer,
    UpdateBase,
    Integrate,
    List,
    Drop,
}

/// What `start` takes, and `read`, which can begin a review as `start` does.
const STARTING: &[Flag] = &[
    Flag::Value("--from", "the base the clean line starts at"),
    Flag::Value("--clean", "the clean line's name"),
    Flag::Value("--copy", "the review to copy: its branch"),
];

impl Verb {
    const ALL: [Verb; 14] = [
        Verb::Start,
        Verb::Read,
        Verb::Review,
        Verb::Write,
        Verb::Git,
        Verb::Switch,
        Verb::Status,
        Verb::Fixup,
        Verb::Resolve,
        Verb::Transfer,
        Verb::UpdateBase,
        Verb::Integrate,
        Verb::List,
        Verb::Drop,
    ];

    fn named(name: &str) -> Option<Verb> {
        Verb::ALL.into_iter().find(|verb| verb.name() == name)
    }

    fn name(self) -> &'static str {
        self.usage().split(' ').next().unwrap_or_default()
    }

    /// How you type it, as HELP shows it.
    fn usage(self) -> &'static str {
        match self {
            Verb::Start => "start --from <base>",
            Verb::Read => "read",
            Verb::Review => "review <branch>",
            Verb::Write => "write",
            Verb::Git => "git <command>",
            Verb::Switch => "switch",
            Verb::Status => "status",
            Verb::Fixup => "fixup <commit>",
            Verb::Resolve => "resolve",
            Verb::Transfer => "transfer [<branch>]",
            Verb::UpdateBase => "update-base [<base>]",
            Verb::Integrate => "integrate",
            Verb::List => "list",
            Verb::Drop => "drop [<branch>]",
        }
    }

    /// Its flags, and how many other arguments it takes.
    fn takes(self) -> (&'static [Flag], usize) {
        match self {
            Verb::Start | Verb::Read => (STARTING, 0),
            Verb::Review => (
                &[Flag::Value("--from", "the base the clean line starts at")],
                1,
            ),
            Verb::Status => (&[Flag::Switch("--porcelain")], 0),
            Verb::Fixup => (&[Flag::Switch("--continue"), Flag::Switch("--abort")], 1),
            Verb::Transfer | Verb::UpdateBase | Verb::Drop => (&[], 1),
            Verb::Integrate => (
                &[
                    Flag::Value("--into", "the branch to ship to"),
                    Flag::Switch("--replay"),
                    Flag::Value("--adopt", "an author whose commits to adopt"),
                    Flag::Value("--no-adopt", "an author whose commits to leave"),
                ],
                0,
            ),
            // git's arguments are git's, and never parsed here.
            Verb::Git | Verb::Write | Verb::Switch | Verb::Resolve | Verb::List => (&[], 0),
        }
    }
}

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
    let Some((name, rest)) = args.split_first() else {
        // Bare `curate` answers "where am I?" if there's an answer, and explains itself if not.
        if repo.session().is_none() {
            say!("{HELP}");
            say!("\nNo review in this repository yet. `curate start --from <base>` begins one.");
            return Ok(0);
        }
        return commands::status(repo, &Args::default());
    };
    let verb = Verb::named(name).ok_or_else(|| no_such_command(name))?;
    if verb == Verb::Git {
        return gitverb::git(repo, rest);
    }
    let (flags, most) = verb.takes();
    let args = Args::parse(rest, flags, most, verb.usage())?;
    match verb {
        Verb::Write | Verb::Read | Verb::Switch => {
            let to = match verb {
                Verb::Write => Mode::Write,
                Verb::Read => Mode::Read,
                _ if repo.mode() == Mode::Read => Mode::Write,
                _ => Mode::Read,
            };
            if let Some(first) = rest.first() {
                // `read --copy <branch>` says how to begin a review, so it only makes sense
                // where there's none to switch into.
                if repo.session().is_some() {
                    return Err(Refused(format!(
                        "{first} begins a review, and this branch already has one"
                    )));
                }
                start::start(repo, &args)?;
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
                start::start(repo, &Args::default())?;
            }
            switch_mode(repo, to)
        }
        Verb::Status => commands::status(repo, &args),
        Verb::List => commands::list(repo),
        Verb::Drop => commands::drop(repo, &args),
        Verb::Start => start::start(repo, &args),
        Verb::Review => review::review(repo, &args),
        Verb::Transfer => transfer::transfer(repo, &args),
        Verb::UpdateBase => base::update_base(repo, &args),
        Verb::Fixup => fixup::fixup(repo, &args),
        Verb::Resolve => fixup::resolve(repo),
        Verb::Integrate => integrate::integrate(repo, &args),
        Verb::Git => unreachable!("handed to git above"),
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

    use super::{HELP, INTERNAL, Verb};

    /// The verbs HELP lists, as `  curate VERB` at the start of a line.
    fn listed() -> Vec<&'static str> {
        HELP.lines()
            .filter_map(|line| line.strip_prefix("  curate "))
            .filter_map(|rest| rest.split_whitespace().next())
            .collect()
    }

    #[test]
    fn every_verb_you_can_type_is_documented_as_you_type_it() {
        for verb in Verb::ALL {
            let line = format!("  curate {}  ", verb.usage());
            assert!(HELP.contains(&line), "{line:?} isn't in HELP");
        }
    }

    #[test]
    fn and_nothing_is_documented_that_does_not_exist() {
        let extra: Vec<_> = listed()
            .into_iter()
            .filter(|name| Verb::named(name).is_none())
            .collect();
        assert!(extra.is_empty(), "{extra:?}");
    }

    /// `hook` is git's to call, not yours.
    #[test]
    fn internal_verbs_are_not_advertised() {
        for verb in INTERNAL {
            assert!(!HELP.contains(&format!("curate {verb}")), "{verb}");
            assert!(Verb::named(verb).is_none(), "{verb}");
        }
    }
}
