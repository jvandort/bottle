//! A thread's sessions (shpool's, in its bottle), and commands run in it.

use std::process::Command;

use serde::Deserialize;

use super::checkouts::{register_lanes, say_gone};
use crate::bottles::State;
use crate::engine::Engine;
use crate::notes;
use crate::zones::{Which, Zone};

use super::CLAUDE;
use super::lifecycle::{bottle_for, bottle_mounts};
use super::others::bring_repos;
use super::pause::resume;
use super::sidecar::{refit, start_sidecar, stop_sidecar};
use super::state::state_of;
use super::{TERM, Thread, lock};

/// What each session runs. Claude carries on with the thread's conversation if it has one, and
/// runs the claude feature's channel, bottle-event, if the bottle has it, so events and other
/// bottles' messages reach its session; both checked in the bottle, at the moment the session
/// starts. The channel is a plugin that the feature's managed settings allow. A bottle whose image
/// is from before the plugin has only an MCP server, which is loaded as a development channel, and
/// Claude Code asks to confirm that each time it starts.
///
/// Before it starts, the notes threads share (notes.rs) are brought up to the user's main, so what
/// they approved since is what Claude reads first. Only a checkout on main, and only a fast-forward:
/// a thread that left one elsewhere, or committed on main, keeps it as it is. Quietly, and whatever
/// happens: Claude starts either way.
///
/// Each repo's notes' rules are linked to in ~/.claude/rules then too, since where they are is the
/// thread's to say, not its image's. `shared` is the notes, with the name of each one's link.
///
/// So is where the checkouts are, and each of `checkouts` is recorded as trusted in ~/.claude.json.
/// The claude feature's CLAUDE_CODE_SANDBOXED keeps Claude from asking about any, but without the
/// record Claude still ignores the permissions.allow of a repo's own .claude/settings.json, and says
/// so.
pub(super) fn session_script(
    session: &str,
    checkouts: &[String],
    shared: &[(String, String)],
) -> String {
    if session != CLAUDE {
        return "exec bash -l".into();
    }
    let q = crate::shell::quote;
    let paths: Vec<String> = shared.iter().map(|(path, _)| q(path)).collect();
    let links: String = shared
        .iter()
        .map(|(path, name)| {
            let rules = q(&format!("{path}/rules"));
            format!(
                "ln -sfn {rules} \"$HOME/.claude/rules/\"{} 2>/dev/null; ",
                q(name)
            )
        })
        .collect();
    let refresh = match paths.is_empty() {
        true => String::new(),
        false => format!(
            "for notes in {}; do \
             [ \"$(git -C $notes symbolic-ref -q --short HEAD 2>/dev/null)\" != main ] || \
             git -C $notes pull -q --ff-only host main >/dev/null 2>&1; done; ",
            paths.join(" ")
        ),
    };
    let trusted: Vec<String> = checkouts.iter().map(|path| q(path)).collect();
    let trust = format!(
        "c=\"$HOME/.claude.json\"; \
         if jq \"reduce \\$ARGS.positional[] as \\$d (.; .projects[\\$d].hasTrustDialogAccepted = true)\" \
         \"$c\" --args {} >\"$c.new\" 2>/dev/null; \
         then mv \"$c.new\" \"$c\"; else rm -f \"$c.new\"; fi; ",
        trusted.join(" ")
    );
    refresh
        + &links
        + &trust
        + concat!(
            "set --; ",
            // Claude keeps a directory's conversations under its path, all but letters and digits
            // made -s.
            "if ls \"$HOME/.claude/projects/$(pwd | sed \"s|[^A-Za-z0-9]|-|g\")\"/*.jsonl >/dev/null 2>&1; ",
            "then set -- --continue; fi; ",
            "if [ -d /usr/local/share/bottle/claude-plugins ]; ",
            "then set -- \"$@\" --channels plugin:events@bottle; ",
            "elif command -v bottle-event >/dev/null; ",
            "then set -- \"$@\" --dangerously-load-development-channels server:events; fi; ",
            "exec claude \"$@\""
        )
}

/// Attaches to the session named by $1, whose command is $2 (as shpool's --cmd takes it). shpool
/// loses a session's screen if a terminal attaches before it has a size, which an exec's can lack at
/// first.
///
/// An attach that fails at once is a session shpool can no longer show: its program may be running,
/// but the thread that passes its output on has died (as shpool-vterm 0.2.2 made it, on a zero-width
/// character), and every attach fails the same way until the session is killed. So it's started
/// again, once: Claude carries on with its conversation, which it keeps as it goes.
pub(super) fn attach_script() -> String {
    format!(
        "attach() {{
  for i in $(seq 20); do [ \"$(stty size)\" = \"0 0\" ] || {{ shpool attach -f \"$1\"; return; }}; sleep 0.1; done
  echo \"bottle: the terminal has no size, so it wasn't attached\" >&2; exit 1
}}
started=$(date +%s)
attach \"$1\" && exit 0
status=$?
[ $(($(date +%s) - started)) -le 1 ] || exit $status
echo \"bottle: shpool couldn't show the $1 session any more, so it's been started again\" >&2
shpool kill \"$1\"
env TERM={TERM} shpool attach --background --dir \"$3\" --cmd \"$2\" \"$1\" || exit $status
attach \"$1\"
"
    )
}

/// What runs `argv` in the thread's bottle (or its sidecar), at its first mount, as genie, with a
/// terminal if `tty`.
pub fn exec_command(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    argv: &[String],
    sidecar: bool,
    tty: bool,
) -> Result<Command, String> {
    engine.command(&bottle_for(engine, zone, thread, sidecar)?, argv, tty)
}

/// Copy as `cp -r` would, between here and threads' bottles (or their sidecars): each side a thread,
/// of any repo, and a path in its bottle, a relative one from its first mount, or None and a path here. Where it
/// went.
pub fn copy(
    engine: &Engine,
    src: (Option<(&Zone, &Thread)>, &str),
    dst: (Option<(&Zone, &Thread)>, &str),
    sidecar: bool,
) -> Result<String, String> {
    let bottle = |thread: Option<(&Zone, &Thread)>| {
        thread
            .map(|(zone, t)| bottle_for(engine, zone, t, sidecar))
            .transpose()
    };
    let (src_bottle, dst_bottle) = (bottle(src.0)?, bottle(dst.0)?);
    engine.copy(
        (src_bottle.as_deref(), src.1),
        (dst_bottle.as_deref(), dst.1),
    )
}

/// Bring the thread to running, and nothing more: no session is started in it until something
/// attaches, as in a new one. False if it was running already.
pub fn start(engine: &Engine, zone: &Zone, thread: &Thread, force: bool) -> Result<bool, String> {
    let was = state_of(engine, zone, thread)?;
    register_lanes(zone, thread)?;
    ensure_running(engine, zone, thread, force)?;
    engine.touch(&thread.bottle)?;
    Ok(was != State::Running)
}

/// Stop the thread's bottle, and its sidecar's, their disks kept: only what's running is lost. Its
/// sessions are hung up first, so Claude has written its conversation out. Its agent isn't asked to
/// get ready, as for a pause: it carries on with that conversation. Nothing starts it but a command
/// for it. False if it was stopped already.
pub fn stop(engine: &Engine, zone: &Zone, thread: &Thread) -> Result<bool, String> {
    let (_held, thread) = &lock::take(engine.task(), zone, thread, "stopped")?;
    let name = &thread.name;
    let state = state_of(engine, zone, thread)?;
    match state {
        State::Running => stop_sessions(engine, thread)?,
        State::Stopped | State::Created => {}
        State::Paused => {
            return Err(format!("thread {name} is paused: it has no bottle to stop"));
        }
        _ => {
            return Err(format!(
                "thread {name}'s bottle, {}, is {state}, so it can't be stopped",
                thread.bottle
            ));
        }
    }
    engine.stop(&thread.bottle)?;
    stop_sidecar(engine, thread)?;
    crate::log::log!("threads", "{name}: stopped");
    Ok(state == State::Running)
}

/// What attaches a terminal to one of the thread's sessions, the thread brought to running first,
/// with a terminal there if `tty`.
pub fn attach_command(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    session: &str,
    force: bool,
    tty: bool,
) -> Result<Command, String> {
    register_lanes(zone, thread)?; // brings its remotes up to this bottle's
    ensure_running(engine, zone, thread, force)?;
    ensure_session(engine, zone, thread, session)?;
    engine.touch(&thread.bottle)?;
    // -f detaches anything else on it: closing a terminal doesn't hang up its attach inside the VM.
    let mounts = bottle_mounts(engine, zone, thread)?; // it starts in the first
    let argv: Vec<String> = vec![
        "sh".into(),
        "-c".into(),
        attach_script(),
        "attach".into(),
        session.into(),
        session_command(session, &mounts, &shared_notes(zone, thread)),
        mounts[0].clone(),
    ];
    engine.command(&thread.bottle, &argv, tty)
}

/// Bring the thread to running: resumed, if it's paused (`force` is resume's), or its bottle started.
pub(super) fn ensure_running(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    force: bool,
) -> Result<(), String> {
    if state_of(engine, zone, thread)? == State::Running {
        return start_sidecar(engine, zone, thread, None);
    }
    let (held, thread) = &lock::take(engine.task(), zone, thread, "started")?;
    engine.forget(&[thread.bottle.clone(), thread.sidecar_bottle()]);
    let was = state_of(engine, zone, thread)?;
    match was {
        State::Paused => {
            crate::task::say!(engine.task(), "threads", "Resuming thread {}...", thread.name);
            resume(held, engine, zone, thread, force)?;
        }
        State::Missing => {
            let pushed = match zone.repo() {
                Some(_) => format!(
                    " What was pushed is in your repo: `git fetch bottle/{}`.",
                    thread.name
                ),
                None => String::new(),
            };
            return Err(format!(
                "thread {name}'s bottle, {bottle}, is gone, and with it everything that wasn't \
                 pushed.{pushed} `bottle delete {name}` removes what's left of \
                 the thread",
                name = thread.name,
                bottle = thread.bottle
            ));
        }
        State::Running => {}
        // Its runner's off: its snapshot, if it has one, is where it can go on from.
        s if s.runner_off() && super::snapshot_taken(zone, thread).is_some() => {
            engine.start(&thread.bottle).map_err(|e| {
                format!(
                    "{e}; or take it over from its snapshot, throwing away what its bottle did since: \
                     `bottle claude {}`, on a terminal, offers to",
                    thread.name
                )
            })?
        }
        _ => {
            say_gone(engine.task(), zone, thread);
            refit(engine, &thread.bottle, thread.settings.spec(zone, Which::Own));
            engine.start(&thread.bottle)?
        }
    }
    // What it was given while it was stopped, before a sidecar is made with its repos.
    let given;
    let thread = if was != State::Paused && !thread.coming.is_empty() {
        match bring_repos(held, engine, zone, thread) {
            Ok((now, _)) => given = now,
            Err(e) => {
                engine.task().check()?;
                crate::task::say!(
                    engine.task(),
                    "threads",
                    "bottle: thread {} goes on without the other repo it was given ({e}); it comes with its next bottle",
                    thread.name
                );
                given = thread.clone();
            }
        }
        &given
    } else {
        thread
    };
    // A resume has made it already, or said why not.
    let bring = matches!(was, State::Stopped | State::Created);
    start_sidecar(engine, zone, thread, bring.then_some(held))
}

pub(super) fn sh(script: impl Into<String>) -> Vec<String> {
    vec!["sh".into(), "-c".into(), script.into()]
}

/// Hang up the bottle's sessions, and wait (a while) for them to exit.
///
/// The hangup is bottle's own: `shpool kill` follows its SIGHUP with a SIGKILL half a second later,
/// too soon for Claude to have written its conversation out.
pub(super) fn stop_sessions(engine: &Engine, thread: &Thread) -> Result<(), String> {
    let pids: Vec<String> = sessions(engine, thread)?
        .iter()
        .map(|s| s.shell_pid.to_string())
        .collect();
    if !pids.is_empty() {
        let mut kill = vec!["kill".to_string(), "-HUP".into()];
        kill.extend(pids.iter().cloned());
        engine.run(&thread.bottle, &kill, None, false)?;
        engine.run(
            &thread.bottle,
            &sh(format!(
                "for i in $(seq 50); do alive=; for p in {}; do kill -0 $p 2>/dev/null && alive=1; done; \
                 [ -z \"$alive\" ] && exit 0; sleep 0.2; done",
                pids.join(" ")
            )),
            None,
            true,
        )?;
    }
    Ok(())
}

/// A shpool session, as `shpool list --json` has it.
#[derive(Deserialize)]
pub(super) struct Session {
    name: String,
    shell_pid: i64,
}

/// The bottle's shpool sessions.
pub(super) fn sessions(engine: &Engine, thread: &Thread) -> Result<Vec<Session>, String> {
    let listed = engine.run(
        &thread.bottle,
        &["shpool".into(), "list".into(), "--json".into()],
        None,
        false,
    )?;
    if listed.code != 0 {
        return Ok(Vec::new());
    }
    #[derive(Deserialize)]
    struct Listed {
        sessions: Vec<Session>,
    }
    let said: Listed =
        serde_json::from_str(&listed.stdout).map_err(|e| format!("shpool list: {e}"))?;
    Ok(said.sessions)
}

pub(super) fn ensure_session(
    engine: &Engine,
    zone: &Zone,
    thread: &Thread,
    session: &str,
) -> Result<(), String> {
    if let Some(listed) = sessions(engine, thread)?
        .into_iter()
        .find(|s| s.name == session)
    {
        let alive = engine.run(
            &thread.bottle,
            &["kill".into(), "-0".into(), listed.shell_pid.to_string()],
            None,
            false,
        )?;
        if alive.code == 0 {
            return Ok(());
        }
        // Its program exited, but shpool keeps the session, and attaching to it would start a
        // plain shell in its place.
        engine.run(
            &thread.bottle,
            &["shpool".into(), "kill".into(), session.into()],
            None,
            false,
        )?;
    }
    let mounts = bottle_mounts(engine, zone, thread)?; // it starts in the first
    let argv: Vec<String> = vec![
        "env".into(),
        format!("TERM={TERM}"),
        "shpool".into(),
        "attach".into(),
        "--background".into(),
        "--dir".into(),
        mounts[0].clone(),
        "--cmd".into(),
        session_command(session, &mounts, &shared_notes(zone, thread)),
        session.into(),
    ];
    let starting = match session {
        CLAUDE => "Starting Claude",
        _ => "Starting a shell",
    };
    engine
        .task()
        .step(starting, || engine.run(&thread.bottle, &argv, None, true))
        .map(|_| ())
}

/// The notes the thread shares, as session_script takes them.
fn shared_notes(zone: &Zone, thread: &Thread) -> Vec<(String, String)> {
    notes::shared(zone, thread)
        .into_iter()
        .map(|s| (s.mount, s.rules))
        .collect()
}

/// What a session runs, as shpool's --cmd takes it.
pub fn session_command(session: &str, checkouts: &[String], shared: &[(String, String)]) -> String {
    ["sh", "-c", &session_script(session, checkouts, shared)]
        .iter()
        .map(|a| crate::shell::quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}
