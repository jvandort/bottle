//! `bottle runner`: the other machines bottle makes bottles on. Runners are runner's, and what's on
//! one, and to be paused or deleted there, is threads' and bottles'. What's asked of you is asked here.

use std::io::IsTerminal;
use std::os::unix::process::CommandExt;

use clap::ArgMatches;

use crate::FAILED;
use bottle_engine::Engine;
use bottle_engine::task::Task;
use bottle_engine::threads::{Clearing, Did, Left};
use bottle_engine::units::ago;
use bottle_engine::{bottles, runner, runners, threads};

use super::output::table;
use super::{Outcome, arg, args, flag, prompt};

pub(super) fn main(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let task = engine.task();
    let (command, matches) = matches.subcommand().unwrap();
    if command == "ls" {
        ls(flag(matches, "json"))?;
        return Ok(0);
    }
    let name = arg(matches, "runner").unwrap();
    match command {
        "add" => {
            runner::add(task, name, arg(matches, "ssh").unwrap()).map_err(|e| e.to_string())?
        }
        "rm" => rm(name)?,
        "check" => check(task, name, flag(matches, "json"))?,
        "detach" if flag(matches, "offline") => detach_offline(task, name)?,
        "detach" => detach(task, name)?,
        "attach" => attach(task, name)?,
        "home" => println!("{}", runners::home(task, name)?),
        _ => {
            // ssh's, from here: it fails as ssh does.
            let error = match runner::ssh_command(task, name, &args(matches, "command")) {
                Ok(mut ssh) => format!("ssh: {}", ssh.exec()),
                Err(e) => e.to_string(),
            };
            eprintln!("bottle: error: {error}");
            return Ok(FAILED.into());
        }
    }
    Ok(0)
}

/// Each runner, where it's reached, whether it's attached (and since when it's not), bottle's bottles
/// on it, and the machines left there when their threads were taken over.
fn ls(json: bool) -> Result<(), String> {
    let mut rows = vec![
        ["RUNNER", "SSH", "STATE", "BOTTLES", "LEFT"]
            .map(String::from)
            .to_vec(),
    ];
    let mut listed = Vec::new();
    for r in runner::list().map_err(|e| e.to_string())? {
        let bottles = bottles::on(&r.name)?;
        let left = runner::left(&r.name).map_err(|e| e.to_string())?;
        let left: Vec<String> = left.into_keys().collect();
        listed.push(serde_json::json!({
            "name": r.name, "ssh": r.ssh, "detached": r.detached.is_some(), "bottles": bottles, "left": left,
        }));
        let names = |names: &[String]| match names {
            [] => "-".to_string(),
            _ => names.join(", "),
        };
        rows.push(vec![
            r.name,
            r.ssh,
            match r.detached {
                Some(at) => format!("detached {}", ago(at)),
                None => "attached".into(),
            },
            names(&bottles),
            names(&left),
        ]);
    }
    if json {
        println!("{}", serde_json::Value::Array(listed));
    } else if rows.len() > 1 {
        table(&rows);
    }
    Ok(())
}

/// Forgotten, but not while bottle has bottles there: their threads are deleted first.
fn rm(name: &str) -> Result<(), String> {
    let there = bottles::on(name)?;
    if !there.is_empty() {
        return Err(format!(
            "runner {name} has bottles: {}; delete their threads first",
            there.join(", ")
        ));
    }
    runner::remove(name).map_err(|e| e.to_string())
}

fn check(task: &Task, target: &str, json: bool) -> Result<(), String> {
    let found = runner::check(task, target).map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "os": found.os, "arch": found.arch, "kvm": found.kvm, "git": found.git,
                "missing": found.missing,
            })
        );
        return Ok(());
    }
    println!("{} {}", found.os, found.arch);
    for m in found.missing {
        println!("missing: {m}");
    }
    Ok(())
}

/// Said when there's nothing to detach.
fn detached_already(name: &str) {
    println!("Runner {name} is detached already: it's safe to turn off");
}

fn detach_offline(task: &Task, name: &str) -> Result<(), String> {
    if runner::is_detached(name).map_err(|e| e.to_string())? {
        detached_already(name);
        return Ok(());
    }
    runner::detach(name, &[]).map_err(|e| e.to_string())?;
    // Its bottles are no longer answered, nor forwarded to.
    bottle_engine::daemon::Serve::new(task).sync(None)?;
    println!("Runner {name} detached, unasked: nothing was stopped or checked");
    Ok(())
}

/// Detached, once nothing runs there: the threads there paused, and its other machines stopped, if
/// you agree.
fn detach(task: &Task, name: &str) -> Result<(), String> {
    let Some(detaching) = threads::detaching(task, name)? else {
        detached_already(name);
        return Ok(());
    };
    if !detaching.running.is_empty() {
        let up = detaching.running.join(", ");
        if !yes(&format!(
            "Running on {name}: {up}. Detaching pauses the threads among them, their snapshots coming here, \
             each one's agent asked to get ready first (the pause waits for its reply), and stops the \
             rest, ending whatever runs in them.\nPause and stop them now? [y/N] "
        )) {
            return Err(format!(
                "runner {name} is still attached, and {up} still running: `bottle runner detach {name}` \
                 again when they can be stopped"
            ));
        }
    }
    detaching.detach(task, &mut |did| match did {
        Did::Paused(thread) => println!("Paused thread {thread}"),
        Did::Stopped(machine) => println!("Stopped {machine}"),
    })?;
    println!("Runner {name} detached: nothing runs on it, so it's safe to turn off");
    Ok(())
}

/// Attached again, once it answers, and what was left there deleted.
fn attach(task: &Task, name: &str) -> Result<(), String> {
    let stopped = threads::attach_runner(task, name, &mut Asking { runner: name })?;
    println!("Runner {name} attached");
    if !stopped.is_empty() {
        println!(
            "Running when it was detached: {}. Their threads' bottles start again when they're next used.",
            stopped.join(", ")
        );
    }
    Ok(())
}

/// You, asked about each machine left on `runner`, told first what it has that its thread's lane
/// doesn't. With no terminal to ask on, each is kept.
struct Asking<'a> {
    runner: &'a str,
}

impl Clearing for Asking<'_> {
    fn agreed(&mut self, left: &Left, lost: &[String]) -> bool {
        let (machine, thread, name) = (&left.machine, &left.thread, self.runner);
        println!(
            "{machine}, left on {name} when thread {thread} was taken over, {}, has:",
            ago(left.at)
        );
        if lost.is_empty() {
            println!("  nothing the lane lacks");
        }
        for line in lost {
            println!("  {line}");
        }
        let agreed = yes(&format!("Delete {machine}? [y/N] "));
        if !agreed {
            println!("Kept {machine} on {name}: `bottle runner attach {name}` asks again");
        }
        agreed
    }

    fn kept_as_latest(&mut self, left: &Left) {
        println!(
            "Kept {} on {}: thread {}, taken over from it, has nothing newer",
            left.machine, self.runner, left.thread
        );
    }

    fn deleted(&mut self, left: &Left) {
        println!("Deleted {}", left.machine);
    }

    fn deleted_disk(&mut self, disk: &str) {
        println!("Deleted disk {disk}, left on {}", self.runner);
    }
}

/// Whether you, asked `question` on a terminal, say yes; no, without one.
fn yes(question: &str) -> bool {
    std::io::stdin().is_terminal()
        && prompt::input(question)
            .is_some_and(|a| matches!(a.trim().to_lowercase().as_str(), "y" | "yes"))
}
