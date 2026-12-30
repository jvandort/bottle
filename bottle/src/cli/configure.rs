//! configure and sidecar: a repo's spec and runner, a thread's settings, its sidecar.

use std::collections::{BTreeMap, BTreeSet};

use clap::ArgMatches;

use bottle_engine::bottles::State;
use bottle_engine::changes::{Changes, Set, Takes};
use bottle_engine::repos::{self, OtherRepo, Repo, Which};
use bottle_engine::runners;
use bottle_engine::specs::Spec;
use bottle_engine::threads::{self, Reaches, Settings, Thread};
use bottle_engine::{Engine, engine};

use super::thread_commands::{interactive, named_thread};
use super::{Named, Outcome, arg, args, flag, replaced, usage_error};

/// The command that configures `which`.
fn command_of(which: Which) -> &'static str {
    match which {
        Which::Own => "configure",
        Which::Sidecar => "sidecar configure",
    }
}

/// What a configure command is given to change. Refused as a usage error if it can't be read, or both
/// gives a feature or a disk and takes it away.
fn changes(matches: &ArgMatches, which: Which) -> Changes {
    let command = command_of(which);
    let refused = |why: String| -> ! { usage_error(command, &why) };
    let mut disks = BTreeMap::new();
    for disk in args(matches, "disk") {
        let Some((path, size)) = disk.rsplit_once(':') else {
            // What --disk was before disks were one thing: its root's size.
            let root = match disk.ends_with(['G', 'g']) {
                true => format!(", or --disk /:{disk} for its root"),
                false => String::new(),
            };
            refused(format!(
                "--disk takes PATH:SIZE, e.g. /data:100G{root}, not {disk}"
            ));
        };
        if (disks.insert(path.to_string(), size.to_uppercase())).is_some() {
            refused(format!("--disk gives {path} twice"));
        }
    }
    let no_disks = args(matches, "no-disk");
    if let Some(both) = no_disks.iter().find(|p| disks.contains_key(*p)) {
        refused(format!("--disk and --no-disk both name {both}"));
    }
    let (features, no_features) = (args(matches, "feature"), args(matches, "no-feature"));
    if let Some(name) = no_features.iter().find(|n| n.contains([':', '='])) {
        refused(format!(
            "--no-feature takes a feature's name alone, e.g. {}",
            repos::name_of(name)
        ));
    }
    let both: BTreeSet<&str> = features
        .iter()
        .map(|f| repos::name_of(f))
        .filter(|n| no_features.iter().any(|t| t == n))
        .collect();
    if !both.is_empty() {
        let both: Vec<&str> = both.into_iter().collect();
        refused(format!(
            "--feature and --no-feature both name {}",
            both.join(", ")
        ));
    }
    // A sidecar's command has no such options.
    let (permissions, no_permissions) = match which {
        Which::Own => (args(matches, "permission"), args(matches, "no-permission")),
        Which::Sidecar => (Vec::new(), Vec::new()),
    };
    if let Some(both) = no_permissions.iter().find(|p| permissions.contains(p)) {
        refused(format!("--permission and --no-permission both name {both}"));
    }
    let text = |value: &str, none: &str| match arg(matches, value) {
        Some(v) => Set::To(v.to_string()),
        None if flag(matches, none) => Set::Unset,
        None => Set::Kept,
    };
    Changes {
        features,
        no_features,
        disks,
        no_disks,
        permissions,
        no_permissions,
        memory: text("memory", "no-memory"),
        runner: text("runner", "no-runner"),
        nested: match matches.get_one::<bool>("nested-virtualization") {
            Some(nested) => Set::To(*nested),
            None if flag(matches, "no-nested-virtualization") => Set::Unset,
            None => Set::Kept,
        },
    }
}

/// A configure command's thread, refused unless it comes first, before any option: a word after a
/// flag that takes none (`--no-disk 50G`) isn't taken for one.
fn thread_first(matches: &ArgMatches, command: &str) {
    let Some(at) = matches.index_of("thread") else {
        return;
    };
    let options = [
        "feature",
        "no-feature",
        "memory",
        "no-memory",
        "disk",
        "no-disk",
        "runner",
        "no-runner",
        "nested-virtualization",
        "no-nested-virtualization",
        "permission",
        "no-permission",
    ];
    let first = options
        .iter()
        .filter(|id| matches.try_contains_id(id).is_ok())
        .filter(|id| matches.value_source(id) == Some(clap::parser::ValueSource::CommandLine))
        .filter_map(|id| matches.index_of(id))
        .min();
    if first.is_some_and(|first| first < at) {
        usage_error(
            command,
            &format!(
                "unexpected argument '{}': the thread comes first, `bottle {command} THREAD [OPTIONS]`",
                arg(matches, "thread").unwrap_or_default()
            ),
        );
    }
}

/// The repo's settings for `which` of its threads' bottles, or with a thread, that one's own.
pub(super) fn configure(engine: &Engine, matches: &ArgMatches, which: Which) -> Outcome {
    let command = command_of(which);
    thread_first(matches, command);
    // The other repos are both bottles', and `bottle configure` alone says them.
    let (add, remove) = match which {
        Which::Own => (args(matches, "git"), args(matches, "no-git")),
        Which::Sidecar => (Vec::new(), Vec::new()),
    };
    let changes_others = !add.is_empty() || !remove.is_empty();
    if !remove.is_empty() && arg(matches, "thread").is_some() {
        usage_error(
            command,
            "--no-git is for the repo's settings alone: a thread keeps every other repo it's been given",
        );
    }
    let changes = changes(matches, which);
    let named = Named::of(matches)?;
    let repo = &named.repo;
    if let Some(name) = &named.name {
        let thread = threads::load(repo, name)?;
        return thread_configure(engine, &changes, &named, &thread, which, &add);
    }
    if !changes.any() && !changes_others {
        let unset = match which {
            Which::Own if repo.spec()?.is_none() => " (the default; nothing set yet)",
            _ => "",
        };
        let others = match which {
            Which::Own => others_text(&listed_others(&repo.repos()?)),
            Which::Sidecar => String::new(),
        };
        println!(
            "{}{unset}{}{others}",
            spec_text(&repo.spec_for(which)?),
            runner_text(repo, which)?,
        );
        return Ok(0);
    }
    // Checked before anything's saved, the runner included, and made again of the settings as they
    // are once the repo's lock is held, as they're saved.
    threads::others_changed(repo, repo.repos()?, &add, &remove)?;
    let spec_of = |current: &Spec| {
        engine::validate_spec(&repos::check_repo_spec(changes.to_spec(current)?, which)?)
    };
    if changes.any_of_spec() {
        spec_of(&repo.spec_for(which)?)?;
    }
    match &changes.runner {
        Set::Kept => {}
        Set::To(runner) => repo.save_runner_for(which, Some(runner))?,
        Set::Unset => repo.save_runner_for(which, None)?,
    }
    let (whose, hint) = match which {
        Which::Own => (format!("{}'s", repo.name), ""),
        Which::Sidecar => (
            format!("{}'s sidecars'", repo.name),
            ". A thread that has one gets it so with its next bottle, and `bottle sidecar add THREAD` gives one to \
             a thread that hasn't",
        ),
    };
    if changes.any_of_spec() {
        let spec = repo.update_spec_for(which, spec_of)?;
        println!(
            "Set {whose} spec: {}{}{hint}",
            spec_text(&spec),
            runner_text(repo, which)?
        );
    } else if changes.any() {
        println!(
            "Set {whose} runner: {}{hint}",
            runner_name(repo.runner_for(which)?, which)
        );
    }
    if changes_others {
        save_others(engine, repo, &add, &remove)?;
    }
    Ok(0)
}

fn save_others(
    engine: &Engine,
    repo: &Repo,
    add: &[String],
    remove: &[String],
) -> Result<(), String> {
    let (others, moved) = threads::save_others(engine.task(), repo, add, remove)?;
    let others = others.as_slice();
    println!(
        "Set {}'s other repos: {}. A thread gets one with its next bottle, a paused one as it resumes, and \
         keeps those it has.",
        repo.name,
        match others {
            [] => "none".into(),
            _ => listed_others(others),
        }
    );
    if !moved.is_empty() {
        println!("Threads that have it where it is now: {}", moved.join(", "));
    }
    Ok(())
}

fn listed_others(others: &[OtherRepo]) -> String {
    let each: Vec<String> = others
        .iter()
        .map(|o| format!("{} ({})", o.name, o.repo.display()))
        .collect();
    each.join(", ")
}

/// A repo's other repos, or a thread's, `listed`, as configure shows them after the rest.
fn others_text(listed: &str) -> String {
    match listed {
        "" => String::new(),
        _ => format!(", other repos {listed}"),
    }
}

/// Those a thread has, each with where its bottle has it, and those of its own still to come.
fn threads_others(thread: &Thread) -> String {
    let each: Vec<String> = thread
        .repos
        .iter()
        .map(|r| format!("{} ({}, at {})", r.name(), r.repo.display(), r.path))
        .chain(
            thread
                .coming
                .iter()
                .map(|o| format!("{} ({}, still to come)", o.name, o.repo.display())),
        )
        .collect();
    each.join(", ")
}

/// A thread's settings, or its sidecar's, as configure shows them: the bottle it gets next, and
/// what of that it overrides of the repo's.
fn settings_text(repo: &Repo, settings: &Settings, which: Which) -> Result<String, String> {
    let spec = settings.spec(repo, which)?;
    let own = |is: bool| if is { " (overridden)" } else { "" };
    let features: Vec<String> = spec
        .features
        .iter()
        .map(|f| {
            let mine = own(settings.features.contains(f));
            format!("{f}{mine}")
        })
        .collect();
    let disks = disks_text(&spec, &|path| own(settings.disks.contains_key(path)));
    let nested = match (spec.nested, settings.nested) {
        (true, mine) => format!(", nested virtualization{}", own(mine.is_some())),
        (false, Some(_)) => ", no nested virtualization (overridden)".into(),
        (false, None) => String::new(),
    };
    let permissions = permissions_text(&spec, &|p| {
        own(settings.permissions.iter().any(|mine| mine == p))
    });
    Ok(format!(
        "features [{}], memory {}{}{disks}{nested}{permissions}, runner {}{}",
        features.join(", "),
        spec.memory,
        own(settings.memory.is_some()),
        runner_name(settings.runner(repo, which)?, which),
        own(settings.runner.is_some())
    ))
}

/// What a running thread has just been given, a line for each repo, with what it costs, for you to weigh
/// a pause.
fn given_text(thread: &Thread, given: &[threads::Given]) -> Vec<String> {
    let each = given.iter().map(|g| {
        let size = match g.kib {
            Some(kib) => format!("{}M", kib.div_ceil(1024)),
            None => "its history".into(),
        };
        format!(
            "Gave thread {} {}, at {}. It adds {size} to each snapshot until you pause and resume the thread",
            thread.name, g.name, g.path
        )
    });
    each.collect()
}

/// When the repos the thread is still to have come.
fn repos_come(engine: &Engine, named: &Named, thread: &Thread) -> Result<String, String> {
    let state = threads::states(engine, &named.repo, std::slice::from_ref(thread))?[&thread.name]
        .status
        .state;
    Ok(match state {
        State::Stopped | State::Created => format!(
            ". The other repo comes as the thread's started: `bottle start {}`",
            named.called(&thread.name)
        ),
        _ => when(engine, named, thread, Which::Own, Takes::REMAKE)?,
    })
}

/// A thread's settings for `which` of its bottles, shown or changed, or the other repos at `add` given it.
fn thread_configure(
    engine: &Engine,
    changes: &Changes,
    named: &Named,
    thread: &Thread,
    which: Which,
    add: &[String],
) -> Outcome {
    let repo = &named.repo;
    let current = match which {
        Which::Own => Some(&thread.settings),
        Which::Sidecar => thread.sidecar.as_ref(),
    };
    if !changes.any() && add.is_empty() {
        let Some(current) = current else {
            println!("Thread {} has no sidecar", thread.name);
            return Ok(0);
        };
        let text = settings_text(repo, current, which)?;
        if which == Which::Sidecar {
            let name = thread.sidecar_bottle();
            let state = engine.status(std::slice::from_ref(&name))?[&name].state;
            println!("{text}; bottle {name}, {state}");
            return Ok(0);
        }
        let state = threads::states(engine, repo, std::slice::from_ref(thread))?[&thread.name]
            .status
            .state;
        println!(
            "{text}{}; thread {}, {state}",
            others_text(&threads_others(thread)),
            thread.name
        );
        return Ok(0);
    }
    let whose = match which {
        Which::Own => format!("thread {}", thread.name),
        Which::Sidecar => format!("thread {}'s sidecar", thread.name),
    };
    let current = current.cloned().unwrap_or_default();
    let settings = changes.to_settings(&current, &whose)?;
    if which == Which::Sidecar {
        if changes.runner == Set::Unset && settings.runner(repo, which)?.is_none() {
            return Err(format!(
                "a sidecar is on a runner of its own; `bottle sidecar remove {}` takes it away",
                named.called(&thread.name)
            ));
        }
        let change =
            |now: Option<&Settings>| changes.to_settings(&now.cloned().unwrap_or_default(), &whose);
        return give_sidecar(engine, named, thread, &change);
    }
    let takes = Takes::of(&current, &settings);
    // Made again of the settings as they are once the thread's lock is held.
    let change = |now: &Settings| changes.to_settings(now, &whose);
    let (thread, given) = threads::set_settings(engine, repo, thread, change, add)?;
    // Given repos and nothing else, only that's said.
    if given.is_empty() || takes != Takes::NOTHING {
        let repos = match add.is_empty() || thread.coming.is_empty() {
            true => String::new(),
            false => repos_come(engine, named, &thread)?,
        };
        println!(
            "Set thread {}: {}{}{}{repos}",
            thread.name,
            settings_text(repo, &thread.settings, which)?,
            others_text(&threads_others(&thread)),
            when(engine, named, &thread, Which::Own, takes)?
        );
    }
    for line in given_text(&thread, &given) {
        println!("{line}");
    }
    Ok(0)
}

pub(super) fn sidecar_add(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    give_sidecar(engine, &named, &thread, &|now| {
        Ok(now.cloned().unwrap_or_default())
    })
}

/// The thread, its sidecar with the settings `change` makes of what they are, over the repo's
/// settings for them, which must come to one with a runner. They're made again of what they are once
/// the thread's lock is held.
fn give_sidecar(
    engine: &Engine,
    named: &Named,
    thread: &Thread,
    change: &dyn Fn(Option<&Settings>) -> Result<Settings, String>,
) -> Outcome {
    let name = named.called(&thread.name);
    let sidecar = change(thread.sidecar.as_ref())?;
    if sidecar.runner(&named.repo, Which::Sidecar)?.is_none() {
        return Err(format!(
            "thread {} has no sidecar; give it one with `bottle sidecar configure {name} --runner RUNNER ...`",
            thread.name,
        ));
    }
    let before = thread.sidecar.clone();
    let (thread, reaches) =
        threads::set_sidecar(engine, &named.repo, thread, |now| change(now).map(Some))?;
    let now = thread.sidecar.as_ref().unwrap();
    let text = settings_text(&named.repo, now, Which::Sidecar)?;
    let when = match reaches {
        Reaches::Now => ". It's there now, as `ssh sidecar` in the thread's bottle".into(),
        Reaches::Started => format!(". It comes as the thread's started: `bottle start {name}`"),
        Reaches::AsItsOwn if before.as_ref() == Some(now) => {
            println!("Thread {} has a sidecar: {text}", thread.name);
            return Ok(0);
        }
        Reaches::AsItsOwn => {
            let takes = Takes::of(&before.unwrap_or_default(), now);
            when(engine, named, &thread, Which::Sidecar, takes)?
        }
    };
    println!("Set thread {}'s sidecar: {text}{when}", thread.name);
    Ok(0)
}

pub(super) fn sidecar_remove(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    if thread.sidecar.is_none() {
        println!("Thread {} has no sidecar", thread.name);
        return Ok(0);
    }
    let (thread, _) = threads::set_sidecar(engine, &named.repo, &thread, |_| Ok(None))?;
    println!(
        "Took thread {}'s sidecar away{}",
        thread.name,
        when(engine, &named, &thread, Which::Sidecar, Takes::REMAKE)?
    );
    Ok(0)
}

pub(super) fn sidecar_stop(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    let stopped = threads::sidecar_stop(engine, &named.repo, &thread)?;
    println!(
        "Thread {}'s sidecar is stopped{}. Start it with: bottle sidecar start {}",
        thread.name,
        if stopped { "" } else { " already" },
        named.called(&thread.name)
    );
    Ok(0)
}

pub(super) fn sidecar_start(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    let started = threads::sidecar_start(engine, &named.repo, &thread)?;
    println!(
        "Thread {}'s sidecar is running{}",
        thread.name,
        if started { "" } else { " already" }
    );
    Ok(0)
}

pub(super) fn sidecar_shell(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    let shell = threads::sidecar_shell_command(engine, &named.repo, &thread, interactive())?;
    match replaced::by(engine.task(), shell, None)? {}
}

/// When a change to it or its sidecar reaches the thread: at once, for one with no bottle.
fn when(
    engine: &Engine,
    named: &Named,
    thread: &Thread,
    which: Which,
    takes: Takes,
) -> Result<String, String> {
    let state = threads::states(engine, &named.repo, std::slice::from_ref(thread))?[&thread.name]
        .status
        .state;
    if matches!(state, State::Paused | State::Missing) {
        return Ok(String::new());
    }
    let name = named.called(&thread.name);
    let restart = match state {
        State::Stopped => format!("`bottle start {name}`"),
        _ if which == Which::Sidecar => {
            format!("`bottle sidecar stop {name}`, then `bottle sidecar start {name}`")
        }
        _ => format!("`bottle stop {name}`, then `bottle start {name}`"),
    };
    let it = match which {
        Which::Own => "the thread's",
        Which::Sidecar => "it's",
    };
    let remake = format!("`bottle pause {name}`, then `bottle claude {name}`");
    Ok(match (takes.restart, takes.remake) {
        (false, false) => String::new(),
        (true, false) => format!(". It comes as {it} next started: {restart}"),
        (false, true) => format!(". It comes with the thread's next bottle: {remake}"),
        (true, true) => format!(
            ". Its memory and nested virtualization come as {it} next started: {restart}. \
             The rest comes with the thread's next bottle: {remake}"
        ),
    })
}

/// `runner`, where `which` is made, as configure shows it.
fn runner_name(runner: Option<String>, which: Which) -> String {
    match (runner, which) {
        (Some(runner), _) if runner != runners::LOCAL => runner,
        (None, Which::Sidecar) => "none".into(),
        _ => "this machine".into(),
    }
}

/// The repo's runner for `which`, after its spec: for bottles of its threads' own, only if it says one.
fn runner_text(repo: &Repo, which: Which) -> Result<String, String> {
    let runner = repo.runner_for(which)?;
    if runner.is_none() && which == Which::Own {
        return Ok(String::new());
    }
    Ok(format!(", runner {}", runner_name(runner, which)))
}

fn spec_text(spec: &Spec) -> String {
    format!(
        "features [{}], memory {}{}{}{}",
        spec.features.join(", "),
        spec.memory,
        disks_text(spec, &|_| ""),
        if spec.nested {
            ", nested virtualization"
        } else {
            ""
        },
        permissions_text(spec, &|_| ""),
    )
}

/// A spec's permissions, as configure says them, each with what `note` says of it; nothing if it
/// gives none.
fn permissions_text(spec: &Spec, note: &dyn Fn(&str) -> &'static str) -> String {
    let each: Vec<String> = (spec.permissions.iter())
        .map(|p| format!("{p}{}", note(p)))
        .collect();
    match each.as_slice() {
        [] => String::new(),
        _ => format!(", permissions [{}]", each.join(", ")),
    }
}

/// A spec's disks, as configure says them: each `PATH:SIZE` and what `note` says of its path, its
/// root first, the default's if it doesn't say.
fn disks_text(spec: &Spec, note: &dyn Fn(&str) -> &'static str) -> String {
    let root = bottle_engine::specs::ROOT;
    let size = format!("{}G", spec.root_gib());
    let disks: Vec<String> = std::iter::once((root, size.as_str()))
        .chain(spec.mounted().map(|(p, s)| (p.as_str(), s.as_str())))
        .map(|(path, size)| format!("{path}:{size}{}", note(path)))
        .collect();
    format!(", disks [{}]", disks.join(", "))
}
