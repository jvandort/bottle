//! A thread's sidecar: a bottle of its own, which the thread's may ssh to.

use crate::advice::{sidecar as sidecar_advice, sidecar_itself};
use crate::bottles::State;
use crate::engine::{self, Engine, Mount, Order};
use crate::specs::Spec;
use crate::task::Task;
use crate::zones::{Which, Zone, check_zone_spec};

use super::checkouts::{checkouts, mounts, paths, thread_advice};
use super::state::state_of;
use super::{Settings, Thread, directory, lock, save};

/// Make the thread's sidecar afresh, from its spec as it is now: the thread's repos and remotes,
/// pushes included, which bottle allows as the thread's bottle may ssh to it.
pub(super) fn make_sidecar(
    held: &lock::Held,
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    repos_: &[Mount],
) -> Result<(), String> {
    let sidecar = thread.sidecar.as_ref().unwrap();
    // Scratch: whatever's left of one is no use.
    let runner = sidecar.runner(zone, Which::Sidecar)?;
    if !delete_sidecar(engine, thread)? {
        return Err(format!(
            "its old one is on runner {}, which is off",
            runner.unwrap_or_default()
        ));
    }
    let Some(runner) = runner else {
        return Err(format!(
            "it has no runner: `bottle sidecar configure {} --runner RUNNER`",
            thread.name
        ));
    };
    let spec = check_zone_spec(
        engine::validate_spec(&sidecar.spec(zone, Which::Sidecar)?)?,
        Which::Sidecar,
    )?;
    let disks = super::disks::place(held, engine.task(), zone, thread, &spec, true, &runner)?;
    engine.create(&Order {
        owner: &directory(zone, &thread.name),
        name: &thread.sidecar_bottle(),
        zone: Some(&zone.path),
        spec: &spec,
        mounts: repos_,
        restored: &[],
        context: &sidecar_itself(&thread.name, &zone.title()),
        runner: Some(&runner),
        sidecar: None,
        disks: &disks,
    })
}

/// Delete the thread's sidecar, if it has one; false if its runner is off, which leaves it to be
/// deleted when the thread next gets one.
pub(super) fn delete_sidecar(engine: &Engine, thread: &Thread) -> Result<bool, String> {
    if thread.broker {
        return Ok(true);
    }
    let name = thread.sidecar_bottle();
    let row = &engine.status(std::slice::from_ref(&name))?[&name];
    if row.state.runner_off() {
        crate::task::say!(
            engine.task(),
            "threads",
            "bottle: thread {t}'s sidecar, {name}, is left on runner {r}, which is off: it's deleted, its record \
             with it, when the runner's on again and the thread next gets a bottle (or `bottle delete {t}`)",
            t = thread.name,
            r = row.bottle.as_ref().map_or("", |b| b.runner.as_str())
        );
        return Ok(false);
    }
    if row.state != State::Missing {
        engine.delete(&name)?;
    }
    Ok(true)
}

/// Whether the thread's bottle was made with its sidecar (it went on without, else), its sidecar's
/// state, from one status of both.
pub(super) fn sidecar_state(engine: &Engine, thread: &Thread) -> Result<(State, bool), String> {
    let names = [thread.bottle.clone(), thread.sidecar_bottle()];
    let rows = engine.status(&names)?;
    let state = rows[&names[1]].state;
    let granted = rows[&names[0]]
        .bottle
        .as_ref()
        .is_some_and(|b| b.ssh.iter().any(|g| g.bottle == names[1]));
    Ok((state, granted))
}

/// What the thread's agent is told of its sidecar.
pub(super) fn sidecar_told(zone: &Zone, thread: &Thread) -> Result<String, String> {
    let Some(sidecar) = &thread.sidecar else {
        return Ok(String::new());
    };
    Ok(sidecar_advice(
        &sidecar.runner(zone, Which::Sidecar)?.unwrap_or_default(),
        &sidecar.spec(zone, Which::Sidecar)?,
        &paths(&checkouts(zone, thread))[0],
    ))
}

/// Make the running thread's sidecar, and let its bottle into it, which goes on as it is if that
/// fails. Its agent isn't told: ~/BOTTLE.md says so, to whatever reads it next.
fn bring_sidecar(
    held: &lock::Held,
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<(), String> {
    let (repos_, checkouts) = mounts(zone, thread)?;
    let told = sidecar_told(zone, thread)?;
    let context = thread_advice(zone, thread, &checkouts, &told);
    make_sidecar(held, engine, zone, thread, &repos_)?;
    engine
        .join(&thread.bottle, &thread.sidecar_bottle(), &context)
        .map_err(|e| match delete_sidecar(&engine.undoing(), thread) {
            Ok(_) => e,
            Err(cleanup) => format!("{e}; deleting it again also failed: {cleanup}"),
        })
}

/// Whether the thread's bottle has its sidecar, whatever that one's state: neither it going on
/// without, nor the sidecar gone.
pub(super) fn has_it((state, granted): (State, bool)) -> bool {
    state != State::Missing && granted
}

/// Start the thread's sidecar with its bottle, if it has one that's stopped: bottle-vm starts only the
/// one asked. One it's without is made, with `bring`, as when its bottle has just been started, and one
/// `bottle sidecar stop` stopped is started only then. Bringing one takes the thread's lock held.
pub(super) fn start_sidecar(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    bring: Option<&lock::Held>,
) -> Result<(), String> {
    let Some(sidecar) = &thread.sidecar else {
        return Ok(());
    };
    let name = &thread.name;
    let (state, granted) = sidecar_state(engine, thread)?;
    if !has_it((state, granted)) {
        let Some(held) = bring else {
            crate::task::say!(
                engine.task(),
                "threads",
                "bottle: thread {name} is without its sidecar: `bottle sidecar add {name}` makes it"
            );
            return Ok(());
        };
        if let Err(e) = bring_sidecar(held, engine, zone, thread) {
            engine.task().check()?;
            crate::task::say!(
                engine.task(),
                "threads",
                "bottle: thread {name} goes on without its sidecar ({e}); `bottle sidecar add {name}` tries again"
            );
        }
        return Ok(());
    }
    if state == State::Running {
        return Ok(());
    }
    let bottle = thread.sidecar_bottle();
    // Stopped by you, it's left so by what only comes to a running thread.
    if bring.is_none() && state == State::Stopped && stopped_by_you(engine, &bottle)? {
        crate::task::say!(
            engine.task(),
            "threads",
            "bottle: thread {name}'s sidecar is stopped: `bottle sidecar start {name}` starts it"
        );
        return Ok(());
    }
    if matches!(state, State::Stopped | State::Created) {
        refit(engine, &bottle, sidecar.spec(zone, Which::Sidecar));
    }
    if let Err(e) = engine.start(&bottle) {
        crate::task::say!(
            engine.task(),
            "threads",
            "bottle: thread {name}'s sidecar didn't start ({e}); the thread goes on without it"
        );
    }
    Ok(())
}

/// Give a stopped bottle the memory, and nested virtualization, its settings come to now. One that
/// can't have them starts as it was, that said.
pub(super) fn refit(engine: &Engine, bottle: &str, spec: Result<Spec, String>) {
    let given = spec
        .and_then(|spec| engine::validate_spec(&spec))
        .and_then(|spec| engine.refit(bottle, &spec));
    if let Err(e) = given {
        crate::task::say!(
            engine.task(),
            "threads",
            "bottle: {bottle} starts with the memory and nested virtualization it had ({e})"
        );
    }
}

/// Stop the thread's sidecar with its bottle, if it has one there: not one whose runner is off.
pub(super) fn stop_sidecar(engine: &Engine, thread: &Thread) -> Result<(), String> {
    if thread.broker {
        return Ok(());
    }
    // By its bottle, not the thread's settings: one taken away since is there until a pause.
    let name = thread.sidecar_bottle();
    let state = engine.status(std::slice::from_ref(&name))?[&name].state;
    if matches!(state, State::Running | State::Stopped) {
        engine.stop(&name).map_err(|e| {
            format!(
                "thread {} is stopped, but its sidecar isn't: {e}",
                thread.name
            )
        })?;
    }
    Ok(())
}

/// Whether the bottle was stopped by a command, not a crash or a restart.
fn stopped_by_you(engine: &Engine, bottle: &str) -> Result<bool, String> {
    let row = &engine.status(std::slice::from_ref(&bottle.to_string()))?[bottle];
    Ok(row.bottle.as_ref().is_some_and(|b| b.stopped))
}

/// Stop the thread's sidecar alone, its disk kept, whatever the thread's doing. Nothing starts it but a
/// command for it, or the thread's own next start. False if it was stopped already.
pub fn sidecar_stop(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<bool, String> {
    let (_held, thread) = &lock::take(engine.task(), zone, thread, "configured")?;
    let (name, bottle) = (&thread.name, thread.sidecar_bottle());
    engine.forget(std::slice::from_ref(&bottle));
    // By its bottle, as stop_sidecar.
    let state = engine.status(std::slice::from_ref(&bottle))?[&bottle].state;
    match state {
        State::Running | State::Stopped | State::Created => engine.stop(&bottle)?,
        State::Missing => return Err(format!("thread {name} has no sidecar to stop")),
        _ => {
            return Err(format!(
                "thread {name}'s sidecar is {state}, so it can't be stopped"
            ));
        }
    }
    crate::log::log!("threads", "{name}: its sidecar stopped");
    Ok(state == State::Running)
}

/// Start the running thread's sidecar, with the memory and nested virtualization its settings come to
/// now. False if it was running already.
pub fn sidecar_start(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<bool, String> {
    let (_held, thread) = &lock::take(engine.task(), zone, thread, "configured")?;
    let bottle = thread.sidecar_bottle();
    engine.forget(&[thread.bottle.clone(), bottle.clone()]);
    let was = engine.status(std::slice::from_ref(&bottle))?[&bottle].state;
    running_sidecar(engine, zone, thread)?;
    if was == State::Running {
        return Ok(false);
    }
    engine.start(&bottle)?;
    crate::log::log!("threads", "{}: its sidecar started", thread.name);
    Ok(true)
}

/// What runs a login shell in the thread's sidecar, at its first mount: only while the
/// thread is running, which is what the sidecar is for. Nothing keeps it: closing the terminal ends
/// it.
pub fn sidecar_shell_command(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    tty: bool,
) -> Result<std::process::Command, String> {
    engine.command(
        &running_sidecar(engine, zone, thread)?,
        &["bash".into(), "-l".into()],
        tty,
    )
}

/// The thread's sidecar's bottle, while the thread runs, which is what it's for; refused, saying
/// why, else. One that's stopped is ready to be started, by the command that's to run in it.
pub(super) fn running_sidecar(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
) -> Result<String, String> {
    if thread.sidecar.is_none() {
        return Err(format!(
            "thread {name} has no sidecar; give it one with `bottle sidecar configure {name} --runner RUNNER ...`",
            name = thread.name
        ));
    }
    let state = state_of(engine, zone, thread)?;
    if state != State::Running {
        return Err(format!(
            "thread {name} is {state}: its sidecar is there while it runs (`bottle claude {name}` or `bottle shell {name}`)",
            name = thread.name
        ));
    }
    let (state, granted) = sidecar_state(engine, thread)?;
    if !has_it((state, granted)) {
        return Err(format!(
            "thread {name} is without its sidecar: `bottle sidecar add {name}` makes it",
            name = thread.name
        ));
    }
    let bottle = thread.sidecar_bottle();
    if matches!(state, State::Stopped | State::Created)
        && let Some(sidecar) = &thread.sidecar
    {
        refit(engine, &bottle, sidecar.spec(zone, Which::Sidecar));
    }
    Ok(bottle)
}

/// When a change to its sidecar reaches a thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reaches {
    /// It had none, and it's there.
    Now,
    /// It has none, and gets it as it's started.
    Started,
    /// It has one, or no bottle: as a change to the thread's own settings does.
    AsItsOwn,
}

/// The thread, with its sidecar as `change` makes it of what it is (None: none), its spec checked
/// first, as it is once the thread's lock is held. A running thread without one gets it now. One
/// that's there is never replaced, or deleted, while the thread has its bottle: it may be at work.
pub fn set_sidecar(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    change: impl FnOnce(Option<&Settings>) -> Result<Option<Settings>, String>,
) -> Result<(Thread, Reaches), String> {
    if thread.broker {
        return Err("the broker has no sidecar".into());
    }
    let (held, thread) = &lock::take(engine.task(), zone, thread, "configured")?;
    let sidecar = change(thread.sidecar.as_ref())?;
    if let Some(sidecar) = &sidecar {
        check_zone_spec(
            engine::validate_spec(&sidecar.spec(zone, Which::Sidecar)?)?,
            Which::Sidecar,
        )?;
    }
    engine.forget(&[thread.bottle.clone(), thread.sidecar_bottle()]);
    let changed = Thread {
        sidecar,
        ..thread.clone()
    };
    if changed != *thread {
        save(held, zone, &changed, Vec::new())?;
    }
    if changed.sidecar.is_none() || has_it(sidecar_state(engine, &changed)?) {
        return Ok((changed, Reaches::AsItsOwn));
    }
    let reaches = match state_of(engine, zone, &changed)? {
        State::Running => {
            bring_sidecar(held, engine, zone, &changed).map_err(|e| {
                format!(
                    "thread {name} goes on without its sidecar: {e}. What it's to have is kept, and \
                     `bottle sidecar add {name}` tries again",
                    name = changed.name
                )
            })?;
            Reaches::Now
        }
        State::Stopped | State::Created => Reaches::Started,
        _ => Reaches::AsItsOwn,
    };
    Ok((changed, reaches))
}

/// Deletes the sidecars on runner `runner` whose threads have no bottle: left there by a pause, or a
/// failed resume, when the runner was off or the deletion failed (delete_sidecar). Nothing of a
/// sidecar is kept through a pause, so nothing is lost. A thread that's being changed meanwhile (one
/// being resumed has its sidecar before its bottle) holds its lock, and is left for the next time.
/// Best effort: what fails is said, and the rest go on.
pub fn delete_left_sidecars(task: &Task, runner: &str) {
    let left = |thread: &Thread,
                bottles: &std::collections::BTreeMap<String, crate::bottles::Bottle>|
     -> bool {
        !thread.broker
            && !bottles.contains_key(&thread.bottle)
            && (bottles.get(&thread.sidecar_bottle())).is_some_and(|b| b.runner == runner)
    };
    let Ok(bottles) = crate::bottles::load() else {
        return;
    };
    let engine = Engine::new(task.clone());
    for zone in crate::zones::known() {
        for thread in super::record::every(&zone).unwrap_or_default() {
            if !left(&thread, &bottles) {
                continue;
            }
            let Ok(Some((_held, thread))) =
                lock::try_take(&zone, &thread, "having its sidecar deleted")
            else {
                continue;
            };
            // Again, now that nothing else can change it.
            if !crate::bottles::load().is_ok_and(|bottles| left(&thread, &bottles)) {
                continue;
            }
            let name = thread.sidecar_bottle();
            match delete_sidecar(&engine, &thread) {
                Ok(true) => crate::task::say!(
                    engine.task(),
                    "threads",
                    "Deleted {name}, thread {}'s sidecar, left on runner {runner} when it had no bottle",
                    thread.name
                ),
                Ok(false) => {}
                Err(e) => crate::task::say!(
                    engine.task(),
                    "threads",
                    "bottle: couldn't delete {name}, thread {}'s sidecar, left on runner {runner}: {e}",
                    thread.name
                ),
            }
        }
    }
}
