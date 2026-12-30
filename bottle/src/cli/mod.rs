//! What you can type, and what happens when you do.

use admin::{
    auth_list, auth_remove, auth_set, serve_restart, serve_start, serve_stop, zone_init, zone_list,
    zone_remove,
};
use commands::command;
use configure::{
    configure, sidecar_add, sidecar_remove, sidecar_shell, sidecar_start, sidecar_stop,
};
use thread_commands::{
    archive, attach, broker_command, cp, delete, exec, new, pause, rename, start_command, stop,
    unarchive,
};

use std::process::ExitCode;
use std::sync::Arc;

use clap::ArgMatches;

use bottle_engine::Engine;
use bottle_engine::task::Task;
use bottle_engine::threads::{self};
use bottle_engine::zones::{self, Which, Zone};

mod admin;
mod commands;
mod configure;
mod interrupt;
mod output;
mod picker;
mod progress;
mod prompt;
mod replaced;
mod runner;
mod thread_commands;
mod tui;

type Outcome = Result<i32, String>;

/// bottle's commands, with `args` (the program's name first).
pub fn main(args: Vec<String>) -> ExitCode {
    let asked = shell_words(&args);
    let matches = match command().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(e) => e.exit(),
    };
    // Everything here is for whoever's at this terminal, and stops at their Ctrl-C.
    let task = &Task::new(Arc::new(progress::Terminal::default()), interrupt::flag());
    // bottle-runner's, as they are: nothing of bottle's runs first.
    if let Some((command @ ("vm" | "disk"), sub)) = matches.subcommand() {
        let args = sub
            .get_many::<String>("arguments")
            .map(|a| a.cloned().collect())
            .unwrap_or_default();
        // `bottle vm` is bottle-runner's `vm`, and `bottle disk` its `disk`.
        return replaced::by_bottle_runner(task, command, args);
    }
    // Not a runner's commands: Ctrl-C ends one where it is.
    if matches.subcommand_name() != Some("runner") {
        interrupt::install();
    }
    bottle_engine::log::to_file("bottle");
    bottle_engine::log::write("command", &asked);
    if !matches!(matches.subcommand_name(), Some("serve" | "runner")) {
        bottle_engine::timing::start(&asked);
    }
    let began = std::time::Instant::now();
    // What folio kept, moved to bottle's home, before bottle reads any of it.
    if let Err(e) = bottle_engine::from_folio::ensure(task) {
        bottle_engine::log::write("command", &format!("failed moving folio's home: {e}"));
        eprintln!("bottle: error: {e}");
        return ExitCode::from(crate::FAILED);
    }
    // What bottle keeps, in the format it reads, before it reads any.
    if let Err(e) = bottle_engine::timing::span("bottle's home", bottle_engine::migrate::ensure) {
        bottle_engine::log::write("command", &format!("failed converting bottle's home: {e}"));
        eprintln!("bottle: error: {e}");
        return ExitCode::from(crate::FAILED);
    }
    // No command is the TUI.
    let (name, sub) = matches.subcommand().unwrap_or(("", &matches));
    // What this command learns of bottles, kept while it runs.
    let engine = &Engine::new(task.clone());
    let outcome = match name {
        "" => tui::main(engine),
        "new" => new(engine, sub),
        "claude" => attach(engine, sub, threads::CLAUDE, "claude"),
        "shell" => attach(engine, sub, threads::SHELL, "shell"),
        "exec" => exec(engine, sub, false, "exec"),
        "cp" => cp(engine, sub, false, "cp"),
        "pause" => pause(engine, sub),
        "stop" => stop(engine, sub),
        "start" => start_command(engine, sub),
        "rename" => rename(engine, sub),
        "archive" => archive(engine, sub),
        "unarchive" => unarchive(engine, sub),
        "delete" => delete(engine, sub),
        "configure" => configure(engine, sub, Which::Own),
        "sidecar" => {
            let (name, sub) = sub.subcommand().unwrap();
            match name {
                "configure" => configure(engine, sub, Which::Sidecar),
                "add" => sidecar_add(engine, sub),
                "remove" => sidecar_remove(engine, sub),
                "stop" => sidecar_stop(engine, sub),
                "start" => sidecar_start(engine, sub),
                "shell" => sidecar_shell(engine, sub),
                "exec" => exec(engine, sub, true, "sidecar exec"),
                _ => cp(engine, sub, true, "sidecar cp"),
            }
        }
        "broker" => broker_command(engine, sub),
        "zone" => match sub.subcommand().unwrap() {
            ("init", sub) => zone_init(sub),
            ("remove", sub) => zone_remove(sub),
            _ => zone_list(),
        },
        "serve" => match sub.subcommand().unwrap() {
            ("start", sub) => serve_start(engine, sub),
            ("restart", sub) => serve_restart(engine, sub),
            _ => serve_stop(engine),
        },
        "auth" => match sub.subcommand().unwrap() {
            ("list", _) => auth_list(),
            ("set", sub) => auth_set(sub),
            (_, sub) => auth_remove(sub),
        },
        _ => runner::main(engine, sub),
    };
    let took = began.elapsed().as_secs_f64();
    // The TUI's reported by view, and whatever it left for is its own.
    if !name.is_empty() {
        bottle_engine::timing::report(&asked);
    }
    match outcome {
        Ok(code) => {
            bottle_engine::log::write("command", &format!("exited {code} in {took:.1}s"));
            ExitCode::from(code as u8)
        }
        Err(e) => {
            bottle_engine::log::write("command", &format!("failed in {took:.1}s: {e}"));
            eprintln!("bottle: error: {e}");
            // Interrupted, as a shell has it: 128 and the signal.
            ExitCode::from(if interrupt::happened() { 130 } else { 1 })
        }
    }
}

/// A command line, as a shell would take it back.
fn shell_words(args: &[String]) -> String {
    let mut words = vec!["bottle".to_string()];
    words.extend(args.iter().skip(1).map(|a| bottle_engine::shell::quote(a)));
    words.join(" ")
}

fn arg<'a>(matches: &'a ArgMatches, name: &str) -> Option<&'a str> {
    matches.get_one::<String>(name).map(String::as_str)
}

fn args(matches: &ArgMatches, name: &str) -> Vec<String> {
    matches
        .get_many::<String>(name)
        .into_iter()
        .flatten()
        .cloned()
        .collect()
}

fn flag(matches: &ArgMatches, name: &str) -> bool {
    matches.get_flag(name)
}

fn current() -> Result<Zone, String> {
    zones::current(None)
}

/// The thread a command is given, and its zone: THREAD, of the zone the working directory is in, or
/// ZONE/THREAD, of any zone bottle knows, wherever it's run.
struct Named {
    zone: Zone,
    /// None if none was given.
    name: Option<String>,
    /// ZONE, as it was given.
    given: Option<String>,
}

impl Named {
    fn of(matches: &ArgMatches) -> Result<Named, String> {
        match arg(matches, "thread") {
            Some(thread) => Named::parse(thread),
            None => Ok(Named {
                zone: current()?,
                name: None,
                given: None,
            }),
        }
    }

    fn parse(thread: &str) -> Result<Named, String> {
        let (zone, name, given) = match thread.split_once('/') {
            Some((given, name)) => (zones::find(given)?, name, Some(given.into())),
            None => (current()?, thread, None),
        };
        Ok(Named {
            zone,
            name: Some(name.into()),
            given,
        })
    }

    /// The repo's thread `name`, as a command run where this one was would be given it.
    fn called(&self, name: &str) -> String {
        match &self.given {
            Some(given) => format!("{given}/{name}"),
            None => name.into(),
        }
    }

    /// Where the branches of the zone's thread `name` are, as a sentence to follow another: the command
    /// that fetches them, run where this one was. Nothing for a zone that isn't a repo.
    fn fetch(&self, name: &str) -> String {
        if self.zone.repo().is_none() {
            return String::new();
        }
        let there = match &self.given {
            Some(_) => format!(
                "-C {} ",
                bottle_engine::shell::quote(&self.zone.path.to_string_lossy())
            ),
            None => String::new(),
        };
        format!(" Its branches: git {there}fetch bottle/{name}")
    }
}

/// A usage error: the command's usage, then why, and exit 2, as clap's own are.
fn usage_error(command: &str, message: &str) -> ! {
    let mut bottle = self::command();
    let sub = command
        .split(' ')
        .fold(&mut bottle, |c, name| c.find_subcommand_mut(name).unwrap());
    eprintln!("{}", sub.render_usage());
    eprintln!("bottle {command}: error: {message}");
    std::process::exit(2)
}

#[cfg(test)]
mod tests {
    use super::commands::command;
    use super::*;
    use bottle_engine::units::{ago, human_size};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn sizes_and_ages_as_bottle_said_them() {
        assert_eq!(human_size(512), "512B");
        assert_eq!(human_size(1536), "1.5K");
        assert_eq!(human_size(3 << 30), "3.0G");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        assert_eq!(ago(now), "just now");
        assert_eq!(ago(now - 7200.5), "2h ago");
        assert_eq!(ago(now + 100.0), "just now");
    }

    #[test]
    fn the_commands_hold_together() {
        command().debug_assert();
    }

    #[test]
    fn an_exec_takes_everything_after_its_thread() {
        let m = command()
            .try_get_matches_from(["bottle", "exec", "-t", "t", "ls", "-la", "--", "x"])
            .unwrap();
        let (_, sub) = m.subcommand().unwrap();
        assert!(sub.get_flag("tty"));
        assert_eq!(args(sub, "argv"), ["ls", "-la", "--", "x"]);
        let m = command()
            .try_get_matches_from(["bottle", "runner", "add", "box", "--ssh", "box"])
            .unwrap();
        let (_, sub) = m.subcommand().unwrap().1.subcommand().unwrap();
        assert_eq!(
            (arg(sub, "runner"), arg(sub, "ssh")),
            (Some("box"), Some("box"))
        );
        // What git runs through GIT_SSH_COMMAND, its options the command's.
        let m = command()
            .try_get_matches_from(["bottle", "runner", "ssh", "box", "ls", "--json", "-la"])
            .unwrap();
        let (_, sub) = m.subcommand().unwrap().1.subcommand().unwrap();
        assert_eq!(args(sub, "command"), ["ls", "--json", "-la"]);
    }
}
