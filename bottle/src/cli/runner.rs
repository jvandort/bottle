//! `bottle runner`: the other machines bottle makes bottles on. Runners are runner's, and what's on
//! one, and to be paused or deleted there, is threads' and bottles'. What's asked of you is asked here.

use std::io::IsTerminal;

use clap::ArgMatches;

use crate::units::ago;
use crate::{FAILED, bottles, builds, runner, runners, threads};

use super::output::table;
use super::{Outcome, arg, args, flag, prompt};

pub(super) fn main(matches: &ArgMatches) -> Outcome {
    let (command, matches) = matches.subcommand().unwrap();
    if command == "ls" {
        ls(flag(matches, "json"))?;
        return Ok(0);
    }
    let name = arg(matches, "runner").unwrap();
    match command {
        "add" => runner::add(name, arg(matches, "ssh").unwrap()).map_err(|e| e.to_string())?,
        "rm" => rm(name)?,
        "check" => check(name, flag(matches, "json"))?,
        "detach" if flag(matches, "offline") => detach_offline(name)?,
        "detach" => detach(name)?,
        "attach" => attach(name)?,
        "home" => println!("{}", runners::home(name)?),
        _ => {
            // ssh's, from here: it fails as ssh does.
            eprintln!(
                "bottle: error: {}",
                runner::become_ssh(name, &args(matches, "command"))
            );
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

fn check(target: &str, json: bool) -> Result<(), String> {
    let found = runner::check(target).map_err(|e| e.to_string())?;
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

/// Whether runner `name` is detached already, which is said.
fn detached_already(name: &str) -> Result<bool, String> {
    let detached = runner::is_detached(name).map_err(|e| e.to_string())?;
    if detached {
        println!("Runner {name} is detached already: it's safe to turn off");
    }
    Ok(detached)
}

fn detach_offline(name: &str) -> Result<(), String> {
    if !detached_already(name)? {
        runner::detach(name, &[]).map_err(|e| e.to_string())?;
        println!("Runner {name} detached, unasked: nothing was stopped or checked");
    }
    Ok(())
}

/// Detached, once nothing runs there: the threads there paused, and its other machines stopped, if
/// you agree.
fn detach(name: &str) -> Result<(), String> {
    if detached_already(name)? {
        return Ok(());
    }
    let running = || {
        runner::running(name).map_err(|e| {
            format!("{e}; if it's off already, `bottle runner detach {name} --offline`")
        })
    };
    let mut stopped = Vec::new();
    let up = running()?;
    if !up.is_empty() {
        if !yes(&format!(
            "Running on {name}: {}. Detaching pauses the threads among them, their snapshots coming here, \
             each one's agent asked to get ready first (the pause waits for its reply), and stops the \
             rest, ending whatever runs in them.\nPause and stop them now? [y/N] ",
            up.join(", ")
        )) {
            return Err(format!(
                "runner {name} is still attached, and {} still running: `bottle runner detach {name}` \
                 again when they can be stopped",
                up.join(", ")
            ));
        }
        // A thread not paused (Ctrl-C, say) leaves the runner attached, and the rest running.
        let paused =
            threads::pause_on(name).map_err(|e| format!("{e}; runner {name} is still attached"))?;
        for thread in &paused {
            println!("Paused thread {thread}");
        }
        for machine in running()? {
            runner::stop(name, &machine).map_err(|e| e.to_string())?;
            println!("Stopped {machine}");
            stopped.push(machine);
        }
        let still = running()?;
        if !still.is_empty() {
            return Err(format!(
                "runner {name} still runs {}: `bottle runner detach {name}` again",
                still.join(", ")
            ));
        }
    }
    runner::detach(name, &stopped).map_err(|e| e.to_string())?;
    println!("Runner {name} detached: nothing runs on it, so it's safe to turn off");
    Ok(())
}

/// Attached again, once it answers, and what was left there deleted.
fn attach(name: &str) -> Result<(), String> {
    let stopped = runner::attach(name).map_err(|e| e.to_string())?;
    // Asked about before anything else is asked of it: a machine kept stays fenced off (bottle serve
    // answers it nothing), and the next attach asks again. What couldn't be deleted leaves the runner
    // detached, and it's tried again.
    if let Err(e) = clear_left(name) {
        runner::detach(name, &stopped).map_err(|e| e.to_string())?;
        return Err(e);
    }
    println!("Runner {name} attached");
    if !stopped.is_empty() {
        println!(
            "Running when it was detached: {}. Their threads' bottles start again when they're next used.",
            stopped.join(", ")
        );
    }
    Ok(())
}

/// Deletes the machines left on runner `name` when their threads were taken over, each that you agree
/// to, told first what it has that its thread's lane doesn't. With no terminal to ask on, each is
/// kept, and the next attach asks again. Then the disks left there, and what nothing wants there.
fn clear_left(name: &str) -> Result<(), String> {
    let mut failed = Vec::new();
    for left in threads::left_on(name)? {
        let (machine, thread) = (&left.machine, &left.thread);
        let Some(lost) = left.loses()? else {
            println!(
                "Kept {machine} on {name}: thread {thread}, taken over from it, has nothing newer"
            );
            continue;
        };
        println!(
            "{machine}, left on {name} when thread {thread} was taken over, {}, has:",
            ago(left.at)
        );
        if lost.is_empty() {
            println!("  nothing the lane lacks");
        }
        for line in &lost {
            println!("  {line}");
        }
        if !yes(&format!("Delete {machine}? [y/N] ")) {
            println!("Kept {machine} on {name}: `bottle runner attach {name}` asks again");
            continue;
        }
        match left.delete() {
            Ok(()) => println!("Deleted {machine}"),
            Err(e) => failed.push(format!("{machine}: {e}")),
        }
    }
    for disk in threads::left_disks_on(name)? {
        match threads::delete_left_disk(name, &disk) {
            Ok(()) => println!("Deleted disk {disk}, left on {name}"),
            Err(e) => failed.push(format!("disk {disk}: {e}")),
        }
    }
    // Sidecars left by threads paused while it was off, and the images nothing wants.
    builds::sweep(&runners::get(name)?);
    if failed.is_empty() {
        return Ok(());
    }
    Err(format!(
        "couldn't delete what's left on {name} ({}): `bottle runner attach {name}` tries again",
        failed.join("; ")
    ))
}

/// Whether you, asked `question` on a terminal, say yes; no, without one.
fn yes(question: &str) -> bool {
    std::io::stdin().is_terminal()
        && prompt::input(question)
            .is_some_and(|a| matches!(a.trim().to_lowercase().as_str(), "y" | "yes"))
}
