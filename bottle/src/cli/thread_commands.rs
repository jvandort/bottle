//! The thread commands: new, claude/shell, exec, cp, stop, start, pause, notes, broker, rename, list, delete.

use std::io::{IsTerminal, Write};
use std::path::Path;

use clap::ArgMatches;

use bottle_engine::Engine;
use bottle_engine::threads::{self, Settings, Thread};
use bottle_engine::units::ago;
use bottle_engine::zones::Zone;
use bottle_engine::{broker, notes, obsidian, zones};

use super::{Named, Outcome, arg, args, current, flag, picker, prompt, replaced};

/// The thread `given` names, THREAD or ZONE/THREAD, which there must be.
pub(super) fn named_thread(given: &str) -> Result<(Named, Thread), String> {
    let named = Named::parse(given)?;
    let thread = threads::load(&named.zone, named.name.as_deref().unwrap_or_default())?;
    Ok((named, thread))
}

pub(super) fn exec(engine: &Engine, matches: &ArgMatches, sidecar: bool, command: &str) -> Outcome {
    let mut argv = args(matches, "argv");
    if argv.first().map(String::as_str) == Some("--") {
        argv.remove(0);
    }
    if argv.is_empty() {
        return Err(format!(
            "give the command to run: `bottle {command} THREAD -- COMMAND`"
        ));
    }
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    let command = threads::exec_command(
        engine,
        &named.zone,
        &thread,
        &argv,
        sidecar,
        flag(matches, "tty"),
    )?;
    match replaced::by(engine.task(), command, None)? {}
}

pub(super) fn cp(engine: &Engine, matches: &ArgMatches, sidecar: bool, command: &str) -> Outcome {
    // THREAD:PATH, if what's before the first colon is a thread of the repo's, or ZONE/THREAD, ZONE
    // one bottle knows, whether or not it has the thread; else a path here.
    let here = current();
    let side = |given: &str| -> Result<(Option<(Named, Thread)>, String), String> {
        let is_thread = |thread: &str| match thread.split_once('/') {
            Some((repo, name)) => threads::is_name(name) && !zones::named(repo).is_empty(),
            None => here.as_ref().is_ok_and(|r| threads::exists(r, thread)),
        };
        if let Some((thread, path)) = given.split_once(':')
            && is_thread(thread)
        {
            let (named, thread) = named_thread(thread)?;
            let path = if path.is_empty() { "." } else { path };
            return Ok((Some((named, thread)), path.into()));
        }
        Ok((None, given.to_string()))
    };
    let (src, dst) = (
        side(arg(matches, "src").unwrap())?,
        side(arg(matches, "dst").unwrap())?,
    );
    if src.0.is_none() && dst.0.is_none() {
        here?;
        return Err(format!(
            "`bottle {command}` copies into or out of a thread's {}: name one, THREAD:PATH",
            if sidecar { "sidecar" } else { "bottle" }
        ));
    }
    let went = threads::copy(
        engine,
        (src.0.as_ref().map(|(n, t)| (&n.zone, t)), &src.1),
        (dst.0.as_ref().map(|(n, t)| (&n.zone, t)), &dst.1),
        sidecar,
    )?;
    match &dst.0 {
        Some((named, thread)) => println!("{}:{went}", named.called(&thread.name)),
        None => println!("{went}"),
    }
    Ok(0)
}

pub(super) fn new(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let thread = start(
        engine,
        &named,
        named.name.as_deref().unwrap_or_default(),
        arg(matches, "from"),
        arg(matches, "runner"),
    )?;
    println!(
        "Work in it with: bottle claude {name}  (or bottle shell {name})",
        name = named.called(&thread.name)
    );
    Ok(0)
}

pub(super) fn start(
    engine: &Engine,
    named: &Named,
    name: &str,
    base: Option<&str>,
    runner: Option<&str>,
) -> Result<Thread, String> {
    let zone = &named.zone;
    bottle_engine::task::say!(
        engine.task(),
        "threads",
        "Starting thread {name} in {}...",
        zone.path.display()
    );
    let thread = threads::create(engine, zone, name, base, false, runner)?;
    println!(
        "Started thread {} in bottle {}.{}",
        thread.name,
        thread.bottle,
        named.fetch(&thread.name)
    );
    // Flushed: attaching next replaces this process, and with it anything still buffered.
    let _ = std::io::stdout().flush();
    Ok(thread)
}

pub(super) fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Whether to start thread `name`, which `bottle COMMAND name` named and isn't there: asked on a
/// terminal, the repo's threads listed, in case it's one of them mistyped. Off a terminal there's
/// no asking, so it's refused, pointing at `bottle new`.
fn agreed_to_start(named: &Named, name: &str, command: &str) -> Result<bool, String> {
    let zone = &named.zone;
    if !interactive() {
        return Err(format!(
            "{} has no thread {name}. Start it with `bottle new {called}`, then `bottle {command} {called}`.",
            zone.path.display(),
            called = named.called(name)
        ));
    }
    let names: Vec<String> = threads::all(zone)?.into_iter().map(|t| t.name).collect();
    if names.is_empty() {
        println!("{} has no threads yet.", zone.path.display());
    } else {
        println!(
            "{} has no thread {name}. Its threads are {}.",
            zone.path.display(),
            names.join(", ")
        );
    }
    // One above where you are may not be the one you meant.
    if zone.plain
        && named.given.is_none()
        && let Ok(here) = std::env::current_dir()
        && here != zone.path
    {
        println!(
            "{} isn't a zone of its own (`bottle zone init` makes it one).",
            here.display()
        );
    }
    let answer = prompt::input(&format!(
        "Start a new thread {name} in {}? [y/N] ",
        zone.path.display()
    ))
    .map(|a| a.trim().to_lowercase());
    if matches!(answer.as_deref(), Some("y" | "yes")) {
        return Ok(true);
    }
    println!("Started nothing.");
    Ok(false)
}

/// The thread the command names (started, if it's new, the command may start one, and you agree),
/// else the one chosen in the picker; None if none was.
pub(super) fn thread_of(
    engine: &Engine,
    matches: &ArgMatches,
    named: &Named,
    command: &str,
    new: bool,
) -> Result<Option<Thread>, String> {
    let zone = &named.zone;
    if let Some(name) = named.name.as_deref() {
        if new && !threads::exists(zone, name) {
            // A name mistyped would make a thread nobody wanted, so one is made only when asked
            // for. One that's not a thread's name at all, or an archived thread's, is refused as
            // ever, by start.
            let archived = threads::archived(zone)?.iter().any(|t| t.name == name);
            if threads::is_name(name) && !archived && !agreed_to_start(named, name, command)? {
                return Ok(None);
            }
            let runner = matches
                .try_get_one::<String>("runner")
                .ok()
                .flatten()
                .map(String::as_str);
            return start(engine, named, name, None, runner).map(Some);
        }
        return threads::load(zone, name).map(Some);
    }
    if !interactive() {
        return Err(format!(
            "give the thread: `bottle {command} THREAD` (choosing one needs a terminal)"
        ));
    }
    let all = threads::all(zone)?;
    if all.is_empty() && !new {
        return Err(format!(
            "{} has no threads; start one with `bottle new THREAD`",
            zone.path.display()
        ));
    }
    let states = threads::states(engine, zone, &all)?;
    let all = threads::recent(zone, all, &states);
    let width = all
        .iter()
        .map(|t| t.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut choices = if new {
        vec![picker::new_thread()]
    } else {
        Vec::new()
    };
    for t in &all {
        let row = &states[&t.name];
        choices.push(picker::Choice {
            label: format!(
                "{:<width$}  {:<8}  {}",
                t.name,
                row.status.state.as_str(),
                ago(threads::last_active(zone, t, row))
            ),
            thread: Some(t.name.clone()),
        });
    }
    let Some(choice) = picker::pick(
        &format!("bottle {command}: choose a thread (j/k, Enter; q to leave)"),
        choices,
    )?
    else {
        return Ok(None);
    };
    if let Some(name) = choice.thread {
        return threads::load(zone, &name).map(Some);
    }
    match prompt::input("The new thread's name: ").map(|n| n.trim().to_string()) {
        Some(name) if !name.is_empty() => start(engine, named, &name, None, None).map(Some),
        _ => Ok(None),
    }
}

pub(super) fn attach(
    engine: &Engine,
    matches: &ArgMatches,
    session: &str,
    command: &str,
) -> Outcome {
    let named = Named::of(matches)?;
    let zone = &named.zone;
    let Some(thread) = thread_of(engine, matches, &named, command, true)? else {
        return Ok(0);
    };
    let thread = placed(engine, matches, zone, thread)?;
    // Without another repo it works in, if that isn't there.
    attached(engine, zone, &thread, session, flag(matches, "force"))?;
    Ok(0)
}

/// This process replaced by one attached to the thread's `session`, the thread brought to running
/// first, and the terminal's title its name: returns only why it couldn't be.
fn attached(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    session: &str,
    force: bool,
) -> Result<(), String> {
    let command = threads::attach_command(engine, zone, thread, session, force, interactive())?;
    match replaced::by(engine.task(), command, Some(&thread.name))? {}
}

/// `thread`, to be brought to running where the command says, if it does: taken over, if its runner's
/// off and it's agreed, onto the one asked for, else this machine; else given the one asked for. Its
/// disks on a runner that's off are offered new ones in their place (offer_new_disks).
fn placed(
    engine: &Engine,
    matches: &ArgMatches,
    zone: &Zone,
    thread: Thread,
) -> Result<Thread, String> {
    let runner = arg(matches, "runner");
    let to = runner.unwrap_or(bottle_engine::runners::LOCAL);
    if let Some(taken) = offer_takeover(engine, zone, &thread, to, flag(matches, "force"))? {
        return Ok(taken);
    }
    let thread = match runner {
        None => thread,
        Some(runner) => {
            let change = |now: &Settings| {
                Ok(Settings {
                    runner: Some(runner.into()),
                    ..now.clone()
                })
            };
            threads::set_settings(engine, zone, &thread, change, &[])?.0
        }
    };
    offer_new_disks(engine, zone, &thread)?;
    Ok(thread)
}

/// `bottle start`: the thread brought to running, paused or stopped, with nothing attached to.
pub(super) fn start_command(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "start", false)? else {
        return Ok(0);
    };
    let thread = placed(engine, matches, &named.zone, thread)?;
    let started = threads::start(engine, &named.zone, &thread, flag(matches, "force"))?;
    println!(
        "Thread {} is running{}. Work in it with: bottle claude {called}  (or bottle shell {called})",
        thread.name,
        if started { "" } else { " already" },
        called = named.called(&thread.name)
    );
    Ok(0)
}

pub(super) fn stop(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "stop", false)? else {
        return Ok(0);
    };
    bottle_engine::task::say!(
        engine.task(),
        "threads",
        "Stopping thread {}...",
        thread.name
    );
    let stopped = threads::stop(engine, &named.zone, &thread)?;
    println!(
        "Thread {} is stopped{}. Start it with: bottle start {}",
        thread.name,
        if stopped { "" } else { " already" },
        named.called(&thread.name)
    );
    Ok(0)
}

/// A paused thread resuming on a runner its disks aren't on, theirs off, given new ones in their
/// place if the user, on a terminal, agrees (typing its name): those are deleted when their runner's
/// attached again. Told no, it's refused. With no terminal to ask on, resuming says why it can't.
fn offer_new_disks(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<(), String> {
    let stranded = threads::disks::stranded_on_resume(engine, zone, thread)?;
    if stranded.is_empty() || !std::io::stdin().is_terminal() {
        return Ok(());
    }
    let name = &thread.name;
    let mut runners: Vec<&str> = stranded.iter().map(|v| v.runner.as_str()).collect();
    runners.dedup();
    println!(
        "Thread {name}'s disks {} are on {}, which is off, and it's to resume elsewhere. It can resume \
         with new ones, empty, and those are deleted when {} is attached again. Or turn {} on, and they're \
         moved as it resumes.",
        stranded
            .iter()
            .map(|v| v.path.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        runners.join(", "),
        runners.join(", "),
        runners.join(", "),
    );
    let typed = prompt::input(&format!("Type {name} to resume with new disks: "))
        .map(|t| t.trim().to_string());
    if typed.as_deref() != Some(name.as_str()) {
        return Err(format!(
            "not resumed: thread {name}'s disks are on {}, which is off",
            runners.join(", ")
        ));
    }
    threads::disks::abandon(engine.task(), zone, thread, &stranded)
}

/// `bottle claude THREAD`, from the TUI: thread `name` of `repo` attached to, taken over onto this
/// machine first if its runner's off and you agree.
pub(super) fn claude(engine: &Engine, zone: &Zone, name: &str) -> Result<(), String> {
    let thread = threads::load(zone, name)?;
    if let Some(taken) =
        offer_takeover(engine, zone, &thread, bottle_engine::runners::LOCAL, false)?
    {
        return attached(engine, zone, &taken, threads::CLAUDE, false);
    }
    offer_new_disks(engine, zone, &thread)?;
    attached(engine, zone, &thread, threads::CLAUDE, false)
}

pub(super) fn pause(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "pause", false)? else {
        return Ok(0);
    };
    bottle_engine::task::say!(
        engine.task(),
        "threads",
        "Pausing thread {}...",
        thread.name
    );
    threads::pause(engine, &named.zone, &thread, !flag(matches, "force"))?;
    println!(
        "Paused thread {}. Resume it with: bottle claude {}",
        thread.name,
        named.called(&thread.name)
    );
    Ok(0)
}

/// A thread whose bottle is on a runner that's off, with a snapshot to go on from, taken over onto
/// runner `to` if the user, on a terminal, agrees (typing its name), having been told what's at
/// stake: Some, the thread as it is then; None if it isn't such a thread, or there's no terminal to
/// ask on (attaching then says why it can't be used, and that this is offered). Told no, it's
/// refused.
fn offer_takeover(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    to: &str,
    force: bool,
) -> Result<Option<Thread>, String> {
    let Some(plan) = threads::takeover_plan(engine, zone, thread, to)? else {
        return Ok(None);
    };
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let name = &thread.name;
    println!(
        "Thread {name}'s bottle is on {runner}, which is {state}. Taking it over resumes it on {to} from its \
         snapshot of {when}, its runner {to} from now on, and throws away whatever its bottle on {runner} \
         did since: that bottle is deleted when {runner} is attached again.",
        runner = plan.runner,
        state = plan.state,
        when = ago(plan.taken),
    );
    if plan.unpushed.is_empty() {
        println!("The snapshot has nothing your lane lacks.");
    } else {
        println!("The snapshot has, beyond your lane:");
        for item in &plan.unpushed {
            println!("  {item}");
        }
    }
    if !plan.disks.is_empty() {
        println!(
            "Its disks there are deleted with it, and it gets new ones on {to}, empty: {}.",
            plan.disks
                .iter()
                .map(|v| v.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let typed =
        prompt::input(&format!("Type {name} to take it over: ")).map(|t| t.trim().to_string());
    if typed.as_deref() != Some(name.as_str()) {
        return Err(format!(
            "not taken over: thread {name}'s bottle is on {}, which is {}",
            plan.runner, plan.state
        ));
    }
    bottle_engine::task::say!(engine.task(), "threads", "Taking over thread {name}...");
    let thread = threads::takeover(engine, zone, thread, &plan, to, force)?;
    println!("Took over thread {name}: it's on {to} now");
    Ok(Some(thread))
}

pub(super) fn broker_command(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let command = arg(matches, "command").unwrap_or("claude");
    let thread = threads::broker()?;
    let notes_path = broker::notes_path(&broker::zone());
    if command == "notes" {
        return open_notes(&notes::ensure(&notes_path, "The broker's notes")?);
    }
    let thread = match thread {
        Some(thread) => thread,
        None if command == "pause" => {
            return Err("there's no broker to pause; `bottle broker` starts it".into());
        }
        None => {
            bottle_engine::task::say!(engine.task(), "threads", "Starting the broker...");
            let thread = threads::start_broker(engine)?;
            println!("Started the broker. Its notes: {}", notes_path.display());
            let _ = std::io::stdout().flush();
            thread
        }
    };
    if command == "pause" {
        bottle_engine::task::say!(engine.task(), "threads", "Pausing the broker...");
        threads::pause(engine, &broker::zone(), &thread, true)?;
        println!("Paused the broker. Resume it with: bottle broker");
        return Ok(0);
    }
    let session = if command == "claude" {
        threads::CLAUDE
    } else {
        threads::SHELL
    };
    attached(engine, &broker::zone(), &thread, session, false)?;
    Ok(0)
}

/// Open the vault in Obsidian, if it's installed; else say where it is.
pub(super) fn open_notes(path: &Path) -> Outcome {
    if obsidian::installed() {
        println!("{}", obsidian::open_vault(path)?);
    } else {
        println!(
            "The notes are in {}: open that folder as a vault in Obsidian.",
            path.display()
        );
    }
    Ok(0)
}

pub(super) fn rename(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, old) = named_thread(arg(matches, "thread").unwrap())?;
    let thread = threads::rename(engine, &named.zone, &old, arg(matches, "new").unwrap())?;
    println!(
        "Renamed thread {} to {}.{} Resume it with: bottle claude {}{}",
        old.name,
        thread.name,
        named.fetch(&thread.name),
        named.called(&thread.name),
        threads::unchanged(&named.zone, &thread)
    );
    Ok(0)
}

pub(super) fn archive(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "archive", false)? else {
        return Ok(0);
    };
    if !archive_asking(engine, &named.zone, &thread)? {
        println!("Not archived.");
        return Ok(1);
    }
    println!(
        "Archived thread {}. Bring it back with: bottle unarchive {}",
        thread.name,
        named.called(&thread.name)
    );
    Ok(0)
}

/// Archive the thread, offering first, on a terminal, to pause one with a bottle (only a paused
/// thread is archived): false if told no. Without a terminal, one with a bottle is refused, as
/// archiving refuses it.
pub(super) fn archive_asking(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<bool, String> {
    let name = &thread.name;
    let state = threads::state_of(engine, zone, thread)?;
    if !thread.broker && threads::pauses_first(state) && std::io::stdin().is_terminal() {
        let typed = prompt::input(&format!(
            "Thread {name} is {state}, and only a paused thread is archived. Pause it first, asking its agent \
             to get ready? [y/N] "
        ));
        if !typed.is_some_and(|t| t.trim().eq_ignore_ascii_case("y")) {
            return Ok(false);
        }
        bottle_engine::task::say!(engine.task(), "threads", "Pausing thread {name}...");
        threads::pause_and_archive(engine, zone, thread)?;
        return Ok(true);
    }
    threads::archive(engine, zone, thread)?;
    Ok(true)
}

pub(super) fn unarchive(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let thread = threads::unarchive(
        engine.task(),
        &named.zone,
        named.name.as_deref().unwrap_or_default(),
    )?;
    println!(
        "Unarchived thread {}.{} Resume it with: bottle claude {}{}",
        thread.name,
        named.fetch(&thread.name),
        named.called(&thread.name),
        threads::unchanged(&named.zone, &thread)
    );
    Ok(0)
}

pub(super) fn delete(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let zone = &named.zone;
    // An archived thread too, by its name: deleting is the one thing done to it by name.
    let thread = match &named.name {
        Some(name) => threads::load_any(zone, name)?,
        None => match thread_of(engine, matches, &named, "delete", false)? {
            Some(thread) => thread,
            None => return Ok(0),
        },
    };
    if !flag(matches, "yes") {
        if !std::io::stdin().is_terminal() {
            return Err(format!(
                "deleting {} needs --yes when there's no terminal to ask on",
                thread.name
            ));
        }
        if !delete_asking(engine, zone, &thread)? {
            println!("Not deleted.");
            return Ok(1);
        }
    } else {
        threads::delete(engine, zone, &thread)?;
    }
    println!(
        "Deleted thread {}{}",
        thread.name,
        threads::unchanged(zone, &thread)
    );
    Ok(0)
}

/// Delete the thread once you, told what that loses, type its name: false if you didn't.
pub(super) fn delete_asking(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<bool, String> {
    let lost = threads::losses(engine, zone, thread)?;
    if lost.is_empty() {
        println!(
            "Deleting {} loses nothing that isn't on your branches or origin's.",
            thread.name
        );
    } else {
        println!("Deleting {} loses:", thread.name);
        for item in &lost {
            println!("  {item}");
        }
    }
    let typed = prompt::input(&format!("Type {} to delete it: ", thread.name))
        .map(|t| t.trim().to_string());
    if typed.as_deref() != Some(thread.name.as_str()) {
        return Ok(false);
    }
    threads::delete(engine, zone, thread)?;
    Ok(true)
}
