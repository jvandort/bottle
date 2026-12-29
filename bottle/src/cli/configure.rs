//! configure and sidecar: a repo's spec and runner, a thread's settings, its sidecar.

use clap::ArgMatches;

use crate::bottles::State;
use crate::engine::{self, Engine};
use crate::repos::{self, OtherRepo, Repo, Which};
use crate::runners;
use crate::specs::Spec;
use crate::threads::{self, Reaches, Settings, Thread};

use super::thread_commands::named_thread;
use super::{Named, Outcome, arg, args, flag, usage_error};

pub(super) fn changes_spec(matches: &ArgMatches) -> bool {
    !args(matches, "feature").is_empty()
        || !args(matches, "no-feature").is_empty()
        || arg(matches, "memory").is_some()
        || flag(matches, "no-memory")
        || nested_given(matches).is_some()
        || flag(matches, "no-nested-virtualization")
        || !args(matches, "disk").is_empty()
        || !args(matches, "no-disk").is_empty()
}

/// A configure command's disks to add, by path, and paths to take away, refused as a usage error
/// if one isn't PATH:SIZE, or a path's both, or given twice.
/// `disks`, as `--disk` and `--no-disk` change them: each taken away, the root to its default, then
/// each given. Refused, as `absent` says of it and of those there are, if one's taken away that isn't
/// there.
fn change_disks(
    matches: &ArgMatches,
    command: &str,
    disks: &mut std::collections::BTreeMap<String, String>,
    absent: impl Fn(&str, &str) -> String,
) -> Result<(), String> {
    let mut given = std::collections::BTreeMap::new();
    for disk in args(matches, "disk") {
        let Some((path, size)) = disk.rsplit_once(':') else {
            // What --disk was before disks were one thing: its root's size.
            let root = match disk.ends_with(['G', 'g']) {
                true => format!(", or --disk /:{disk} for its root"),
                false => String::new(),
            };
            usage_error(
                command,
                &format!("--disk takes PATH:SIZE, e.g. /data:100G{root}, not {disk}"),
            );
        };
        if given
            .insert(path.to_string(), size.to_uppercase())
            .is_some()
        {
            usage_error(command, &format!("--disk gives {path} twice"));
        }
    }
    let taken = args(matches, "no-disk");
    if let Some(both) = taken.iter().find(|p| given.contains_key(*p)) {
        usage_error(command, &format!("--disk and --no-disk both name {both}"));
    }
    let had = listed(&disks.keys().map(String::as_str).collect::<Vec<_>>());
    for path in &taken {
        // The root's size, the default again: a bottle always has one.
        if disks.remove(path).is_none() && path != crate::specs::ROOT {
            return Err(absent(path, &had));
        }
    }
    disks.extend(given);
    Ok(())
}

/// Whether it's to have nested virtualization, if a configure command says.
fn nested_given(matches: &ArgMatches) -> Option<bool> {
    matches.get_one::<bool>("nested-virtualization").copied()
}

/// The command that configures `which`.
fn command_of(which: Which) -> &'static str {
    match which {
        Which::Own => "configure",
        Which::Sidecar => "sidecar configure",
    }
}

/// Whether a configure command was given anything to change: else it shows.
pub(super) fn changes(matches: &ArgMatches) -> bool {
    changes_spec(matches) || arg(matches, "runner").is_some() || flag(matches, "no-runner")
}

/// `spec` as a configure command changes it: features added (one there already gets the options
/// given) or taken away, memory, disk or nested
/// virtualization set, or the default again.
pub(super) fn changed(spec: &Spec, matches: &ArgMatches, command: &str) -> Result<Spec, String> {
    let mut spec = spec.clone();
    let (given, taken) = feature_args(matches, command);
    let features = repos::merge_features(&spec.features, &given);
    let there: Vec<&str> = features.iter().map(|f| repos::name_of(f)).collect();
    for name in &taken {
        if !there.contains(&name.as_str()) {
            return Err(format!(
                "there's no feature {name} to take away (features: {})",
                listed(&there)
            ));
        }
    }
    let kept: Vec<String> = features
        .iter()
        .filter(|f| !taken.iter().any(|t| t == repos::name_of(f)))
        .cloned()
        .collect();
    spec.features = kept;
    if let Some(memory) = arg(matches, "memory") {
        spec.memory = memory.into();
    }
    if flag(matches, "no-memory") {
        spec.memory = repos::DEFAULT_MEMORY.into();
    }
    if let Some(nested) = nested_given(matches) {
        spec.nested = nested;
    }
    if flag(matches, "no-nested-virtualization") {
        spec.nested = false;
    }
    change_disks(matches, command, &mut spec.disks, |path, had| {
        format!("there's no disk at {path} to take away (disks: {had})")
    })?;
    Ok(spec)
}

/// `names`, as an error lists them.
pub(super) fn listed(names: &[&str]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// A configure command's features to add, and names to take away, refused as a usage error if one
/// to take away has options, or one's both.
pub(super) fn feature_args(matches: &ArgMatches, command: &str) -> (Vec<String>, Vec<String>) {
    let (given, taken) = (args(matches, "feature"), args(matches, "no-feature"));
    for name in &taken {
        if name.contains(':') || name.contains('=') {
            usage_error(
                command,
                &format!(
                    "--no-feature takes a feature's name alone, e.g. {}",
                    repos::name_of(name)
                ),
            );
        }
    }
    let mut both: Vec<&str> = given
        .iter()
        .map(|g| repos::name_of(g))
        .filter(|n| taken.iter().any(|t| t == n))
        .collect();
    both.sort();
    both.dedup();
    if !both.is_empty() {
        usage_error(
            command,
            &format!("--feature and --no-feature both name {}", both.join(", ")),
        );
    }
    (given, taken)
}

/// A configure command's thread, refused unless it comes first, before any option: a word after a
/// flag that takes none (`--no-disk 50G`) isn't taken for one.
pub(super) fn thread_first(matches: &ArgMatches, command: &str) {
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
        "disk",
        "no-disk",
    ];
    let first = options
        .iter()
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
    let named = Named::of(matches)?;
    let repo = &named.repo;
    if let Some(name) = &named.name {
        let thread = threads::load(repo, name)?;
        return thread_configure(engine, matches, &named, &thread, which, &add);
    }
    if !changes(matches) && !changes_others {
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
    let mut spec = Spec::default();
    let others = threads::others_changed(repo, &add, &remove)?;
    if changes_spec(matches) {
        // Checked before anything's saved, the runner included.
        spec = engine::validate_spec(&repos::check_repo_spec(
            changed(&repo.spec_for(which)?, matches, command)?,
            which,
        )?)?;
    }
    if arg(matches, "runner").is_some() || flag(matches, "no-runner") {
        repo.save_runner_for(which, arg(matches, "runner"))?;
    }
    let (whose, hint) = match which {
        Which::Own => (format!("{}'s", repo.name), ""),
        Which::Sidecar => (
            format!("{}'s sidecars'", repo.name),
            ". A thread that has one gets it so with its next bottle, and `bottle sidecar add THREAD` gives one to \
             a thread that hasn't",
        ),
    };
    if changes_spec(matches) {
        repo.save_spec_for(which, &spec)?;
        println!(
            "Set {whose} spec: {}{}{hint}",
            spec_text(&spec),
            runner_text(repo, which)?
        );
    } else if changes(matches) {
        println!(
            "Set {whose} runner: {}{hint}",
            runner_name(repo.runner_for(which)?, which)
        );
    }
    if changes_others {
        save_others(repo, &others)?;
    }
    Ok(0)
}

fn save_others(repo: &Repo, others: &[OtherRepo]) -> Result<(), String> {
    let moved = threads::save_others(repo, others)?;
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

/// `current`, a thread's settings or its sidecar's, as a configure command changes them: features
/// added or given other options, or ones of its own taken away; its own memory, disk, runner
/// or nested virtualization given, or taken away.
pub(super) fn settings_changed(
    current: &Settings,
    matches: &ArgMatches,
    command: &str,
    whose: &str,
) -> Result<Settings, String> {
    let (given, taken) = feature_args(matches, command);
    let own: Vec<&str> = current.features.iter().map(|f| repos::name_of(f)).collect();
    for name in &taken {
        if !own.contains(&name.as_str()) {
            return Err(format!(
                "{whose} doesn't override feature {name} (overridden: {}); one the repo gives can't be taken away",
                listed(&own)
            ));
        }
    }
    let kept: Vec<String> = current
        .features
        .iter()
        .filter(|f| !taken.iter().any(|t| t == repos::name_of(f)))
        .cloned()
        .collect();
    // The root's size, taken away, is the repo's again.
    let mut disks = current.disks.clone();
    change_disks(matches, command, &mut disks, |path, had| {
        format!(
            "{whose} doesn't give a disk at {path} (its own: {had}); one the repo gives can't be taken away"
        )
    })?;
    let given_or = |value: &str, none: &str, now: &Option<String>| match arg(matches, value) {
        Some(v) => Some(v.to_string()),
        None if flag(matches, none) => None,
        None => now.clone(),
    };
    Ok(Settings {
        features: repos::merge_features(&kept, &given),
        memory: given_or("memory", "no-memory", &current.memory),
        runner: given_or("runner", "no-runner", &current.runner),
        nested: match nested_given(matches) {
            Some(nested) => Some(nested),
            None if flag(matches, "no-nested-virtualization") => None,
            None => current.nested,
        },
        disks,
    })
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
    Ok(format!(
        "features [{}], memory {}{}{disks}{nested}, runner {}{}",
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
        _ => when(engine, named, thread, Which::Own, Change::REMADE)?,
    })
}

/// A thread's settings for `which` of its bottles, shown or changed, or the other repos at `add` given it.
fn thread_configure(
    engine: &Engine,
    matches: &ArgMatches,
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
    if !changes(matches) && add.is_empty() {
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
    let settings = settings_changed(&current, matches, command_of(which), &whose)?;
    if which == Which::Sidecar {
        if flag(matches, "no-runner") && settings.runner(repo, which)?.is_none() {
            return Err(format!(
                "a sidecar is on a runner of its own; `bottle sidecar remove {}` takes it away",
                named.called(&thread.name)
            ));
        }
        return give_sidecar(engine, named, thread, settings);
    }
    let change = Change::of(&current, &settings);
    let (thread, given) = threads::set_settings(engine, repo, thread, settings, add)?;
    // Given repos and nothing else, only that's said.
    if given.is_empty() || change != Change::of(&current, &current) {
        let repos = match add.is_empty() || thread.coming.is_empty() {
            true => String::new(),
            false => repos_come(engine, named, &thread)?,
        };
        println!(
            "Set thread {}: {}{}{}{repos}",
            thread.name,
            settings_text(repo, &thread.settings, which)?,
            others_text(&threads_others(&thread)),
            when(engine, named, &thread, Which::Own, change)?
        );
    }
    for line in given_text(&thread, &given) {
        println!("{line}");
    }
    Ok(0)
}

pub(super) fn sidecar_add(engine: &Engine, matches: &ArgMatches) -> Outcome {
    let (named, thread) = named_thread(arg(matches, "thread").unwrap())?;
    let sidecar = thread.sidecar.clone().unwrap_or_default();
    give_sidecar(engine, &named, &thread, sidecar)
}

/// The thread, its sidecar with `sidecar` over the repo's settings for them, which must come to one
/// with a runner.
fn give_sidecar(engine: &Engine, named: &Named, thread: &Thread, sidecar: Settings) -> Outcome {
    let name = named.called(&thread.name);
    if sidecar.runner(&named.repo, Which::Sidecar)?.is_none() {
        return Err(format!(
            "thread {} has no sidecar; give it one with `bottle sidecar configure {name} --runner RUNNER ...`",
            thread.name,
        ));
    }
    let before = thread.sidecar.clone();
    let (thread, reaches) = threads::set_sidecar(engine, &named.repo, thread, Some(sidecar))?;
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
            let change = Change::of(&before.unwrap_or_default(), now);
            when(engine, named, &thread, Which::Sidecar, change)?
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
    let (thread, _) = threads::set_sidecar(engine, &named.repo, &thread, None)?;
    println!(
        "Took thread {}'s sidecar away{}",
        thread.name,
        when(engine, &named, &thread, Which::Sidecar, Change::REMADE)?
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
    match threads::sidecar_shell(engine, &named.repo, &thread)? {}
}

/// What of a bottle a change of its settings changes, by when it can have it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Change {
    /// Its memory, or its nested virtualization: as it's started.
    restarted: bool,
    /// Its features, disk, runner, or repos, or that it's there: when it's made again.
    remade: bool,
}

impl Change {
    const REMADE: Change = Change {
        restarted: false,
        remade: true,
    };

    fn of(before: &Settings, after: &Settings) -> Change {
        let rest = |s: &Settings| Settings {
            memory: None,
            nested: None,
            ..s.clone()
        };
        Change {
            restarted: (&before.memory, before.nested) != (&after.memory, after.nested),
            remade: rest(before) != rest(after),
        }
    }
}

/// When a change to it or its sidecar reaches the thread: at once, for one with no bottle.
pub(super) fn when(
    engine: &Engine,
    named: &Named,
    thread: &Thread,
    which: Which,
    change: Change,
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
    Ok(match (change.restarted, change.remade) {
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

pub(super) fn spec_text(spec: &Spec) -> String {
    format!(
        "features [{}], memory {}{}{}",
        spec.features.join(", "),
        spec.memory,
        disks_text(spec, &|_| ""),
        if spec.nested {
            ", nested virtualization"
        } else {
            ""
        },
    )
}

/// A spec's disks, as configure says them: each `PATH:SIZE` and what `note` says of its path, its
/// root first, the default's if it doesn't say.
fn disks_text(spec: &Spec, note: &dyn Fn(&str) -> &'static str) -> String {
    let root = crate::specs::ROOT;
    let size = format!("{}G", spec.root_gib());
    let disks: Vec<String> = std::iter::once((root, size.as_str()))
        .chain(spec.mounted().map(|(p, s)| (p.as_str(), s.as_str())))
        .map(|(path, size)| format!("{path}:{size}{}", note(path)))
        .collect();
    format!(", disks [{}]", disks.join(", "))
}
