//! What isn't a thread's or a runner's: bottle serve, credentials, repos.

use std::io::IsTerminal;

use clap::ArgMatches;

use bottle_engine::Engine;
use bottle_engine::{auth, broker, daemon, features, threads, zones};

use super::output::table;
use super::{Outcome, arg, flag, prompt};

pub(super) fn serve_start(engine: &Engine, matches: &ArgMatches) -> Outcome {
    if !flag(matches, "foreground") {
        println!(
            "{}",
            if daemon::Serve::new(engine.task()).start()? {
                "Started bottle serve"
            } else {
                "bottle serve is already running"
            }
        );
        return Ok(0);
    }
    // Here, in this command's place, its output this terminal's.
    let mut serve = daemon::command()
        .spawn()
        .map_err(|e| format!("bottle serve: {e}"))?;
    let status = serve.wait().map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(1))
}

pub(super) fn serve_restart(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let if_running = flag(matches, "if-running");
    let was = daemon::Serve::new(engine.task()).restart(if_running)?;
    // Quiet when there was nothing to do, for the build that runs it.
    if was {
        println!("Restarted bottle serve");
    } else if !if_running {
        println!("Started bottle serve");
    }
    Ok(0)
}

pub(super) fn serve_stop(engine: &Engine) -> Outcome {
    println!(
        "{}",
        if daemon::stop(engine.task())? {
            "Stopped bottle serve"
        } else {
            "bottle serve isn't running"
        }
    );
    Ok(0)
}

pub(super) fn auth_list() -> Outcome {
    // Every credential is held by bottle serve, so what's worth showing is where it's spent: the
    // hosts it's attached to, as the feature declares them (${option} is filled in from a bottle's
    // own options).
    let mut rows = vec![
        [
            "CREDENTIAL",
            "FEATURE",
            "STATUS",
            "ATTACHED TO",
            "DESCRIPTION",
        ]
        .map(String::from)
        .to_vec(),
    ];
    for (declared, set) in auth::status()? {
        rows.push(vec![
            declared.credential.name.clone(),
            declared.feature.clone(),
            credential_status(&declared, set)?,
            declared.credential.inject.hosts.join(", "),
            declared.credential.description.clone(),
        ]);
    }
    table(&rows);
    Ok(0)
}

/// Whether the Keychain has it, and the file read before the Keychain, if the credential has one.
pub(super) fn credential_status(declared: &auth::Declared, set: bool) -> Result<String, String> {
    let status = if set { "set" } else { "not set" };
    let Some(properties) = &declared.credential.properties else {
        return Ok(status.into());
    };
    let mut path = properties.clone();
    for (name, value) in features::load(&declared.feature)?.values() {
        path = path.replace(&format!("${{{name}}}"), &value.text());
    }
    Ok(format!("{path}, else {status}"))
}

pub(super) fn auth_set(matches: &ArgMatches) -> Outcome {
    let name = arg(matches, "name").unwrap();
    let value = if std::io::stdin().is_terminal() {
        prompt::getpass(&format!("{name}: "))?
    } else {
        let mut value = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut value)
            .map_err(|e| e.to_string())?;
        value
    };
    auth::set_value(name, &value)?;
    println!("Stored {name}. Bottles with it get it when they next start.");
    Ok(0)
}

pub(super) fn auth_remove(matches: &ArgMatches) -> Outcome {
    let name = arg(matches, "name").unwrap();
    if auth::remove(name)? {
        println!("Removed {name}");
    } else {
        println!("{name} wasn't set");
    }
    Ok(0)
}

pub(super) fn zone_init(matches: &ArgMatches) -> Outcome {
    let zone = zones::init(
        arg(matches, "dir").unwrap_or(".").as_ref(),
        arg(matches, "name"),
    )?;
    println!(
        "{} is a zone, called {}. From anywhere, its threads are {}/THREAD.",
        zone.path.display(),
        zone.name,
        zone.called(&zones::known())
    );
    Ok(0)
}

pub(super) fn zone_remove(matches: &ArgMatches) -> Outcome {
    let given = arg(matches, "zone").unwrap();
    threads::remove_zone(&zones::find(given)?)?;
    println!("Removed {given}");
    Ok(0)
}

pub(super) fn zone_list() -> Outcome {
    let mut rows = vec![["ZONE", "PATH", "THREADS"].map(String::from).to_vec()];
    let known = zones::known();
    for zone in &known {
        let place = if zone.path == zones::owned_path(broker::NAME) {
            "(the broker)".to_string()
        } else if zone.path.is_dir() {
            zone.path.display().to_string()
        } else {
            format!("{} (gone)", zone.path.display())
        };
        rows.push(vec![
            zone.called(&known),
            place,
            threads::all(zone)?.len().to_string(),
        ]);
    }
    table(&rows);
    Ok(0)
}
