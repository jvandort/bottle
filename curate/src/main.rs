//! curate: two lines, a working line you write on and a clean line you ship (see README.md).
//!
//! One module per seam, and the dependencies run one way:
//!
//! ```text
//!     error     Refused, the error a command refuses with
//!     executable  the path hooks name to run curate by
//!     timing    how long each command took, in .git/curate/log
//!     gitcmd    every call made to git, and reading merge-tree's output
//!     state     what a review is: Session, Repo, the invariant, the versions
//!     modes     the mode switch, two renames and a symbolic-ref
//!     upstream  bringing the working line along when its upstream moves while you read
//!     hooks     the four hooks, installing them and handling them
//!     branches  which branch to review, and getting onto it
//!     carry     copying a review onto a rebased branch, and finding its base
//!     start     beginning one: which branch, the base, and naming the clean line
//!     review    pausing the review you are in to read another
//!     transfer  copying the review you are in onto the branch that replaced it
//!     base      moving the review you are in onto a new base, in place
//!     integrate shipping a finished review, adopting others' commits on the way
//!     fixup     folding into an existing clean commit, and its conflicts
//!     gitverb   `curate git <command>`: borrow write mode for one command
//!     commands  status, list, drop
//!     pick      choosing from a list: the keys, and drawing it with crossterm
//!     ui        asking, when there is a terminal to ask at
//!     cli       the verbs, HELP, and dispatching to the modules above
//! ```
//!
//! The one place that could have gone circular is a mode switch wanting to offer `start` when
//! there is no review. cli checks for one before it switches, and decides what to do about
//! there being none.
//!
//! It replaces the Python curate in curate/curate/, which stays only until its tests are
//! migrated, since a few of them import it.

/// A line on stdout. A reader that went away, such as `| head`, isn't curate's failure.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

mod base;
mod branches;
mod carry;
mod cli;
mod commands;
mod error;
mod executable;
mod fixup;
mod gitcmd;
mod gitverb;
mod hooks;
mod integrate;
mod modes;
mod pick;
mod review;
mod start;
mod state;
mod timing;
mod transfer;
mod ui;
mod upstream;

use std::process::ExitCode;

fn main() -> ExitCode {
    timing::start();
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let code = cli::run(&args);
    // A hook git fires under curate's own git returns before doing anything, and the call that
    // fired it already carries its cost.
    if !(args.first().is_some_and(|verb| verb == "hook") && hooks::under_curate()) {
        timing::flush(&args, &code.to_string());
    }
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

#[cfg(test)]
mod tests {
    //! This file's doc comment is the only place the seams are written down. Ported from the
    //! Python's ModuleList, which checked curate/__init__.py's.

    use std::collections::BTreeSet;

    const DOC: &str = include_str!("main.rs");

    /// Each module, from the files beside this one.
    fn modules() -> BTreeSet<String> {
        std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                name.strip_suffix(".rs").map(str::to_string)
            })
            .filter(|name| name != "main")
            .collect()
    }

    /// The modules the doc comment describes, the first word of each of its indented lines.
    fn described() -> BTreeSet<String> {
        DOC.lines()
            .filter_map(|line| line.strip_prefix("//!     "))
            .filter_map(|rest| rest.split(' ').next())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_module_is_described() {
        let described = described();
        for module in modules() {
            assert!(described.contains(&module), "{module} isn't described");
        }
    }

    #[test]
    fn and_nothing_is_described_that_is_gone() {
        let gone: Vec<_> = described().difference(&modules()).cloned().collect();
        assert!(gone.is_empty(), "{gone:?}");
    }
}
