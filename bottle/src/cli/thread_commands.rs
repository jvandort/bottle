//! The thread commands: new, claude/shell, exec, cp, stop, start, pause, notes, broker, rename, list, delete.

use std::io::{IsTerminal, Write};
use std::path::Path;

use clap::ArgMatches;

use crate::bottles::State;
use crate::engine::Engine;
use crate::repos::{Repo, Which};
use crate::threads::{self, Settings, Thread};
use crate::{broker, notes, notes_menu, obsidian, picker, prompt, repos};

use super::output::{ago, human_size};
use super::{Named, Outcome, arg, args, current, flag};

/// The thread `given` names, THREAD or REPO/THREAD, which there must be.
pub(super) fn named_thread(given: &str) -> Result<(Named, Thread), String> {
    let named = Named::parse(given)?;
    let thread = threads::load(&named.repo, named.name.as_deref().unwrap_or_default())?;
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
    match threads::exec(
        engine,
        &named.repo,
        &thread,
        &argv,
        sidecar,
        flag(matches, "tty"),
    )? {}
}

pub(super) fn cp(engine: &Engine, matches: &ArgMatches, sidecar: bool, command: &str) -> Outcome {
    // THREAD:PATH, if what's before the first colon is a thread of the repo's, or REPO/THREAD, REPO
    // one bottle knows, whether or not it has the thread; else a path here.
    let here = current();
    let side = |given: &str| -> Result<(Option<(Named, Thread)>, String), String> {
        let is_thread = |thread: &str| match thread.split_once('/') {
            Some((repo, name)) => threads::is_name(name) && !repos::named(repo).is_empty(),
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
        (src.0.as_ref().map(|(n, t)| (&n.repo, t)), &src.1),
        (dst.0.as_ref().map(|(n, t)| (&n.repo, t)), &dst.1),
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
    let repo = &named.repo;
    crate::log::say!(
        "threads",
        "Starting thread {name} in {}...",
        repo.path.display()
    );
    let thread = threads::create(engine, repo, name, base, false, runner)?;
    println!(
        "Started thread {} in bottle {}. Its branches: {}",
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
    let repo = &named.repo;
    if !interactive() {
        return Err(format!(
            "{} has no thread {name}. Start it with `bottle new {called}`, then `bottle {command} {called}`.",
            repo.path.display(),
            called = named.called(name)
        ));
    }
    let names: Vec<String> = threads::all(repo)?.into_iter().map(|t| t.name).collect();
    if names.is_empty() {
        println!("{} has no threads yet.", repo.path.display());
    } else {
        println!(
            "{} has no thread {name}. Its threads are {}.",
            repo.path.display(),
            names.join(", ")
        );
    }
    let answer = prompt::input(&format!("Start a new thread {name}? [y/N] "))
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
    let repo = &named.repo;
    if let Some(name) = named.name.as_deref() {
        if new && !threads::exists(repo, name) {
            // A name mistyped would make a thread nobody wanted, so one is made only when asked
            // for. One that's not a thread's name at all, or an archived thread's, is refused as
            // ever, by start.
            let archived = threads::archived(repo)?.iter().any(|t| t.name == name);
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
        return threads::load(repo, name).map(Some);
    }
    if !interactive() {
        return Err(format!(
            "give the thread: `bottle {command} THREAD` (choosing one needs a terminal)"
        ));
    }
    let all = threads::all(repo)?;
    if all.is_empty() && !new {
        return Err(format!(
            "{} has no threads; start one with `bottle new THREAD`",
            repo.path.display()
        ));
    }
    let states = threads::states(engine, repo, &all)?;
    let all = threads::recent(repo, all, &states);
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
                ago(threads::last_active(repo, t, row))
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
        return threads::load(repo, &name).map(Some);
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
    let repo = &named.repo;
    let Some(thread) = thread_of(engine, matches, &named, command, true)? else {
        return Ok(0);
    };
    let thread = placed(engine, matches, repo, thread)?;
    // Without another repo it works in, if that isn't there.
    match threads::attach(engine, repo, &thread, session, flag(matches, "force"))? {}
}

/// `thread`, to be brought to running where the command says, if it does: taken over, if its runner's
/// off and it's agreed, onto the one asked for, else this machine; else given the one asked for. Its
/// disks on a runner that's off are offered new ones in their place (offer_new_disks).
fn placed(
    engine: &Engine,
    matches: &ArgMatches,
    repo: &Repo,
    thread: Thread,
) -> Result<Thread, String> {
    let runner = arg(matches, "runner");
    let to = runner.unwrap_or(crate::runners::LOCAL);
    if let Some(taken) = offer_takeover(engine, repo, &thread, to, flag(matches, "force"))? {
        return Ok(taken);
    }
    let thread = match runner {
        None => thread,
        Some(runner) => {
            let settings = Settings {
                runner: Some(runner.into()),
                ..thread.settings.clone()
            };
            threads::set_settings(engine, repo, &thread, settings, &[])?.0
        }
    };
    offer_new_disks(engine, repo, &thread)?;
    Ok(thread)
}

/// `bottle start`: the thread brought to running, paused or stopped, with nothing attached to.
pub(super) fn start_command(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "start", false)? else {
        return Ok(0);
    };
    let thread = placed(engine, matches, &named.repo, thread)?;
    let started = threads::start(engine, &named.repo, &thread, flag(matches, "force"))?;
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
    crate::log::say!("threads", "Stopping thread {}...", thread.name);
    let stopped = threads::stop(engine, &named.repo, &thread)?;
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
fn offer_new_disks(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<(), String> {
    let stranded = threads::disks::stranded_on_resume(engine, repo, thread)?;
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
    threads::disks::abandon(repo, thread, &stranded)
}

/// `bottle claude THREAD`, from the menu: thread `name` of `repo` attached to, taken over onto this
/// machine first if its runner's off and you agree.
pub(crate) fn claude(
    engine: &Engine,
    repo: &Repo,
    name: &str,
) -> Result<std::convert::Infallible, String> {
    let thread = threads::load(repo, name)?;
    if let Some(taken) = offer_takeover(engine, repo, &thread, crate::runners::LOCAL, false)? {
        return threads::attach(engine, repo, &taken, threads::CLAUDE, false);
    }
    offer_new_disks(engine, repo, &thread)?;
    threads::attach(engine, repo, &thread, threads::CLAUDE, false)
}

pub(super) fn pause(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "pause", false)? else {
        return Ok(0);
    };
    crate::log::say!("threads", "Pausing thread {}...", thread.name);
    threads::pause(engine, &named.repo, &thread, !flag(matches, "force"))?;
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
    repo: &Repo,
    thread: &Thread,
    to: &str,
    force: bool,
) -> Result<Option<Thread>, String> {
    let Some(plan) = threads::takeover_plan(engine, repo, thread, to)? else {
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
        when = super::output::ago(plan.taken),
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
    crate::log::say!("threads", "Taking over thread {name}...");
    let thread = threads::takeover(engine, repo, thread, &plan, to, force)?;
    println!("Took over thread {name}: it's on {to} now");
    Ok(Some(thread))
}

pub(super) fn broker_command(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let command = arg(matches, "command").unwrap_or("claude");
    let identity = broker::repo();
    let mut thread = if threads::exists(&identity, broker::NAME) {
        Some(threads::load(&identity, broker::NAME)?)
    } else {
        None
    };
    let notes_path = broker::notes_path(&identity);
    if command == "notes" {
        return open_notes(&notes::ensure(&notes_path, "The broker's notes")?);
    }
    if thread.is_none() && command == "pause" {
        return Err("there's no broker to pause; `bottle broker` starts it".into());
    }
    if thread.is_none() {
        crate::log::say!("threads", "Starting the broker...");
        thread = Some(threads::create(
            engine,
            &identity,
            broker::NAME,
            None,
            true,
            None,
        )?);
        println!("Started the broker. Its notes: {}", notes_path.display());
        let _ = std::io::stdout().flush();
    }
    let thread = thread.unwrap();
    if command == "pause" {
        crate::log::say!("threads", "Pausing the broker...");
        threads::pause(engine, &identity, &thread, true)?;
        println!("Paused the broker. Resume it with: bottle broker");
        return Ok(0);
    }
    let session = if command == "claude" {
        threads::CLAUDE
    } else {
        threads::SHELL
    };
    match threads::attach(engine, &identity, &thread, session, false)? {}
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

/// `bottle` alone: the menu (notes_menu.rs), in the repo's view in a repo, else the global.
/// Without a terminal, that view listed.
pub(super) fn menu(engine: &Engine) -> Outcome {
    let repo = repos::current(None).ok();
    if interactive() {
        notes_menu::run(engine, repo.as_ref())?;
    } else {
        let view = notes_menu::View::starting(repo.as_ref());
        // Printed once: its sizes walked now.
        let mut items = notes_menu::items(engine, &view, repo.as_ref())?;
        notes_menu::walk_all(&mut items);
        print!("{}", notes_menu::listing(&items));
    }
    Ok(0)
}

pub(super) fn rename(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, old) = named_thread(arg(matches, "thread").unwrap())?;
    let thread = threads::rename(engine, &named.repo, &old, arg(matches, "new").unwrap())?;
    println!(
        "Renamed thread {} to {}. Its branches: {}; resume it with: bottle claude {}{}",
        old.name,
        thread.name,
        named.fetch(&thread.name),
        named.called(&thread.name),
        threads::unchanged(&named.repo, &thread)
    );
    Ok(0)
}

pub(super) fn archive(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let Some(thread) = thread_of(engine, matches, &named, "archive", false)? else {
        return Ok(0);
    };
    if !archive_asking(engine, &named.repo, &thread)? {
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
pub(crate) fn archive_asking(
    engine: &Engine,
    repo: &Repo,
    thread: &Thread,
) -> Result<bool, String> {
    let name = &thread.name;
    let state = threads::state_of(engine, repo, thread)?;
    let mut thread = thread.clone();
    if !thread.broker
        && !matches!(state, State::Paused | State::Missing)
        && std::io::stdin().is_terminal()
    {
        let typed = prompt::input(&format!(
            "Thread {name} is {state}, and only a paused thread is archived. Pause it first, asking its agent \
             to get ready? [y/N] "
        ));
        if !typed.is_some_and(|t| t.trim().eq_ignore_ascii_case("y")) {
            return Ok(false);
        }
        crate::log::say!("threads", "Pausing thread {name}...");
        threads::pause(engine, repo, &thread, true)?;
        thread = threads::load(repo, name)?;
    }
    threads::archive(engine, repo, &thread)?;
    Ok(true)
}

pub(super) fn unarchive(matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let thread = threads::unarchive(&named.repo, named.name.as_deref().unwrap_or_default())?;
    println!(
        "Unarchived thread {}. Its branches: {}; resume it with: bottle claude {}{}",
        thread.name,
        named.fetch(&thread.name),
        named.called(&thread.name),
        threads::unchanged(&named.repo, &thread)
    );
    Ok(0)
}

/// The table of `repo`'s threads the menu's repo view shows, most recently active first, its
/// header first.
pub(crate) fn thread_table(engine: &Engine, repo: &Repo) -> Result<Vec<Vec<String>>, String> {
    let repo = repo.clone();
    use crate::timing::span;
    let all = span("threads", || threads::all(&repo))?;
    let states = span("states", || threads::states(engine, &repo, &all))?;
    let all = span("most recent first", || threads::recent(&repo, all, &states));
    // Who, how lately, and how it is first; where it runs last.
    let mut rows = vec![
        [
            "THREAD", "ACTIVE", "STATE", "SNAPSHOT", "", "DISK", "RUNNER", "SIDECAR",
        ]
        .map(String::from)
        .to_vec(),
    ];
    // Every disk each thread has on runners, its bottle's and its sidecar's roots too, and how
    // much of each is used, asked of each runner they're on once.
    let disks: Vec<Vec<threads::disks::Disk>> = all
        .iter()
        .map(|t| threads::disks::load(&repo, t))
        .collect::<Result<_, _>>()?;
    let held: Vec<(Vec<_>, Vec<_>)> = all
        .iter()
        .zip(&disks)
        .map(|(t, disks)| {
            let row = &states[&t.name];
            (
                threads::disks::held(disks, false, row.status.bottle.as_ref()),
                threads::disks::held(disks, true, row.sidecar_bottle.as_ref()),
            )
        })
        .collect();
    let on = held
        .iter()
        .flat_map(|(own, sidecar)| own.iter().chain(sidecar))
        .map(|d| d.runner.clone())
        .collect();
    let used = span("disks", || threads::disks::used_on(&on));
    for (thread, (own, of_sidecar)) in all.iter().zip(&held) {
        let row = &states[&thread.name];
        let state = row.status.state;
        // Its snapshot's size and age, paused or not: a resumed thread keeps the one it came from.
        // Two columns under SNAPSHOT, its age then its size: the second's header is blank.
        let (snapshot_age, snapshot_size) = threads::snapshot_size(&repo, thread)
            .zip(threads::snapshot_taken(&repo, thread))
            .map_or(("-".to_string(), String::new()), |(size, taken)| {
                (ago(taken), human_size(size))
            });
        // Where its bottle is; for one without, where its next is made.
        let bottle = row.status.bottle.as_ref();
        let runner = match bottle.map(|b| b.runner.as_str()).filter(|r| !r.is_empty()) {
            Some(runner) => runner.to_string(),
            None => threads::runner_of(&repo, thread)?.unwrap_or_else(|| "local".into()),
        };
        // Its sidecar's runner, and how it is, unless there's none to speak of (a paused thread's).
        let sidecar = match &thread.sidecar {
            None => "-".to_string(),
            Some(s) => {
                let runner = s
                    .runner(&repo, Which::Sidecar)?
                    .unwrap_or_else(|| "none".into());
                let state = match row.sidecar {
                    Some(State::Missing) | None => runner,
                    Some(state) => format!("{runner} ({state})"),
                };
                // Its disks, if it has any.
                match threads::disks::cell(of_sidecar, &used) {
                    used if used.is_empty() => state,
                    used => format!("{state} {used}"),
                }
            }
        };
        let disk = match threads::disks::cell(own, &used) {
            used if used.is_empty() => "-".to_string(),
            used => used,
        };
        rows.push(vec![
            thread.name.clone(),
            ago(threads::last_active(&repo, thread, row)),
            state.to_string(),
            snapshot_age,
            snapshot_size,
            disk,
            runner,
            sidecar,
        ]);
    }
    // Only if a thread has one.
    if held.iter().all(|(own, _)| own.is_empty()) {
        for row in &mut rows {
            row.remove(5);
        }
    }
    Ok(rows)
}

pub(super) fn delete(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let named = Named::of(matches)?;
    let repo = &named.repo;
    // An archived thread too, by its name: deleting is the one thing done to it by name.
    let thread = match &named.name {
        Some(name) => threads::load_any(repo, name)?,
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
        if !delete_asking(engine, repo, &thread)? {
            println!("Not deleted.");
            return Ok(1);
        }
    } else {
        threads::delete(engine, repo, &thread)?;
    }
    println!(
        "Deleted thread {}{}",
        thread.name,
        threads::unchanged(repo, &thread)
    );
    Ok(0)
}

/// Delete the thread once you, told what that loses, type its name: false if you didn't.
pub(crate) fn delete_asking(engine: &Engine, repo: &Repo, thread: &Thread) -> Result<bool, String> {
    let lost = threads::losses(engine, repo, thread)?;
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
    threads::delete(engine, repo, thread)?;
    Ok(true)
}
