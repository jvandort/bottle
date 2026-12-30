//! Making a bottle: its mounts and sidecar planned, its machine made and set up, rolled back if that fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::control::{HEADS, NO_FETCH_THROUGH, Remote, UPSTREAM};
use crate::git::bottle_git;
use crate::machines::Create;
use crate::repos::{self, Repo};
use crate::shell::quote as q;
use crate::specs::Spec;
use crate::task::Task;
use crate::{builds, features, runners, services};

use super::bind::binding;
use super::context::{context, machine_env};
use super::machine::runner_of;
use super::machine::{
    delete, ensure_running, exec, exec_setting_up, in_bottle, memory_mib, network, place,
    point_at_host, sh, start_machine, verify_contract,
};
use super::record::Made;
use super::record::{make, now, update};
use super::state::Known;
use super::{Bottle, CONTEXT_FILE, Mount, NETWORK, ORIGIN, SshGrant, USER, load};

/// A bottle to make: named `name`, from `spec`, with `mounts`, its creator's `context` for
/// ~/BOTTLE.md, on `runner` (None: this machine), that may ssh to its `sidecar`, if it's given one,
/// with `disks` (each by its name, at a path its spec gives a disk: there already, on `runner`);
/// its record kept in `owner`, its creator's directory. What's to be at the `restored` paths of its
/// mounts is its creator's to put there, from a snapshot: nothing is checked out at them.
#[derive(Clone, Copy)]
pub struct Order<'a> {
    pub owner: &'a Path,
    pub name: &'a str,
    pub spec: &'a Spec,
    pub mounts: &'a [MountRequest],
    pub restored: &'a [String],
    pub context: &'a str,
    pub runner: Option<&'a str>,
    pub sidecar: Option<&'a str>,
    pub disks: &'a [(String, String)],
}

/// A mount as create is asked for one: the repo, checked out at `path`, from `checkout`, served
/// `remotes`.
pub struct MountRequest {
    pub path: String,
    pub repo: PathBuf,
    /// A branch or commit (default: origin's default branch, else what's checked out).
    pub checkout: Option<String>,
    /// Remote specs.
    pub remotes: Vec<String>,
    /// Its objects fetched over its remotes, rather than mounted: for a small repo, so it costs
    /// the machine no device (a VM has few on x86_64; see bottle-vm's boot).
    pub fetched: bool,
    /// The remote whose branch of the same name the checked-out branch tracks, so `git pull` and
    /// `git push` know where; None: it tracks nothing.
    pub tracks: Option<String>,
    /// Whether the repo's own feature is the bottle's too (features/repo.rs). Never for one whose
    /// commits an agent makes without review.
    pub feature: Option<Needed>,
}

/// Whether a bottle can do without a repo's own feature.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Needed {
    /// The bottle isn't made if it can't have it: the repo the bottle is for.
    Must,
    /// It's made without it, and that said: another repo that comes with it, whose mistakes, or
    /// different needs, don't keep it from its own work.
    May,
}

/// Create a bottle from a spec: its features and memory, from the thread's (threads.rs).
///
/// `name` is the bottle's identity (its thread's): a taken name is refused rather than numbered.
/// Each mount is a repo whose objects are mounted (or fetched) and whose remotes are served,
/// checked out at its path (a thread's /workspace and /notes, and the notes it shares; the broker's
/// /notes alone). Nothing is registered in a repo: the thread reads what it pushes from its lane.
/// Its machine is on `runner`. With `sidecar`, it may ssh to that bottle, as `sidecar`. Its record
/// is kept in `owner`, its thread's directory.
pub fn create(known: &Known, order: &Order) -> Result<Bottle, String> {
    let Order {
        owner,
        name,
        spec,
        mounts,
        restored,
        context,
        runner,
        sidecar,
        disks,
    } = *order;
    let runner = runner.unwrap_or(runners::LOCAL);
    let on = runners::get(known.task(), runner)?;
    let spec = spec.canonical(Some(on.memory_mib()?), &place(runner))?;
    let existing = load()?;
    if existing.contains_key(name) {
        return Err(format!(
            "a bottle named {} already exists",
            crate::quoted(name)
        ));
    }
    let grants = plan_sidecar(sidecar, &existing)?;
    check_disks(disks, mounts)?;
    let planned = plan_mounts(mounts)?;
    let (wanted, repo_features) =
        with_repo_features(&spec.features, mounts, &planned, Some(known.task()))?;
    let installed: Vec<String> = features::resolve(&wanted)?
        .iter()
        .map(|f| f.spec())
        .collect();
    // From finding its image until its machine is on it, and that's recorded: the sweep waits.
    let held = builds::hold(known.task())?;
    let image = || {
        known.task().step("Checking its image", || {
            builds::ensure_built(&installed, &repo_features, &on)
        })
    };
    let (found, mut built) = image()?;
    known.warn_unset(name, &installed)?;

    let now = now();
    let bottle = Bottle {
        name: name.into(),
        id: crate::uuid(),
        image: features::BASE.into(),
        created: now,
        status: Made::Creating,
        features: installed.clone(),
        spec,
        mounts: planned.iter().map(|(m, _)| m.clone()).collect(),
        context: context.into(),
        runner: runner.into(),
        ssh: grants,
        network_version: 0,
        last_active: now,
        stopped: false,
        disks: disks.to_vec(),
    };
    let repos: Vec<Repo> = planned.into_iter().map(|(_, r)| r).collect();
    let bring_up =
        |image: &builds::Image| bring_up(known, bottle.clone(), &repos, restored, image, owner);
    let bottle = match bring_up(&found) {
        // Another bottle process found it stale, and deleted it, since this one found it.
        Err(e) if builds::is_gone(&e) => {
            let (found, rebuilt) = image()?;
            built |= rebuilt;
            bring_up(&found)?
        }
        made => made?,
    };
    drop(held);
    // What's stale now that a bottle's on what was built. Best effort: the bottle is made.
    if built {
        builds::sweep(&on);
    }
    let mounts: Vec<String> = bottle
        .mounts
        .iter()
        .map(|m| {
            format!(
                "{} at {} on {}",
                m.repo,
                m.branch.clone().unwrap_or_else(|| m.commit.clone()),
                m.path
            )
        })
        .collect();
    crate::log::log!(
        "bottles",
        "{}: created on {}, {}, features {}",
        bottle.name,
        bottle.runner,
        if mounts.is_empty() {
            "no repo".to_string()
        } else {
            mounts.join(", ")
        },
        if bottle.features.is_empty() {
            "none".to_string()
        } else {
            bottle.features.join(", ")
        }
    );
    Ok(bottle)
}

/// Refused if one of `disks` is at a repo's path, or within one, or one a repo's path is within.
fn check_disks(disks: &[(String, String)], mounts: &[MountRequest]) -> Result<(), String> {
    use crate::specs::within;
    for (_, path) in disks {
        if let Some(mount) = mounts
            .iter()
            .find(|m| within(path, &m.path) || within(&m.path, path))
        {
            return Err(format!(
                "a disk can't be at {path}: {} is there",
                mount.path
            ));
        }
    }
    Ok(())
}

/// `specs`, the features a spec asks for, with those its repos' own features need, and those
/// features: of the repos `asked` says to, each at the commit it starts at. In their repos' order by
/// key, so bottles for the same repos share an image whichever each is for.
fn with_repo_features(
    specs: &[String],
    asked: &[MountRequest],
    planned: &[(Mount, Repo)],
    told: Option<&Task>,
) -> Result<(Vec<String>, Vec<features::repo::RepoFeature>), String> {
    let (mut wanted, mut all) = (specs.to_vec(), Vec::new());
    for (ask, (mount, repo)) in asked.iter().zip(planned) {
        let Some(needed) = ask.feature else { continue };
        let found = features::repo::find(&repo.key(), &repo.path, &mount.commit).and_then(|f| {
            let Some(found) = f else { return Ok(None) };
            let with = features::repo::merge(&wanted, &found.requires)?;
            // Together too: each may be fine alone.
            features::resolve(&with)?;
            Ok(Some((with, found)))
        });
        match (found, needed) {
            (Ok(None), _) => {}
            (Ok(Some((with, found))), _) => {
                wanted = with;
                all.push(found);
            }
            (Err(e), Needed::Must) => return Err(e),
            (Err(e), Needed::May) => {
                let Some(task) = told else { continue };
                crate::task::say!(
                    task,
                    "bottles",
                    "Going on without {}'s own feature: {e}",
                    repo.name
                );
            }
        }
    }
    all.sort_by(|a, b| a.repo.cmp(&b.repo));
    Ok((wanted, all))
}

/// The features a bottle with `specs` and `mounts` is made with, as create works them out: with
/// those the mounted repos' own need, and those. Nothing's made, or said.
pub fn features_with(
    specs: &[String],
    mounts: &[MountRequest],
) -> Result<(Vec<String>, Vec<features::repo::RepoFeature>), String> {
    let planned = plan_mounts(mounts)?;
    with_repo_features(specs, mounts, &planned, None)
}

/// Each requested mount worked out, with its repo, all at once, as each asks git a few things;
/// nothing written.
pub(super) fn plan_mounts(requests: &[MountRequest]) -> Result<Vec<(Mount, Repo)>, String> {
    std::thread::scope(|scope| {
        let planning: Vec<_> = requests
            .iter()
            .map(|request| scope.spawn(|| plan_mount(request)))
            .collect();
        planning.into_iter().map(|p| p.join().unwrap()).collect()
    })
}

fn plan_mount(request: &MountRequest) -> Result<(Mount, Repo), String> {
    let toplevel = repos::toplevel(&request.repo)?;
    let repo = Repo::new(repos::name(&toplevel)?, toplevel);
    repos::check_complete(&repo)?;
    let start = start_at(&repo, request.checkout.as_deref())?;
    let served = request
        .remotes
        .iter()
        .map(|r| Remote::parse(r))
        .collect::<Result<Vec<_>, _>>()?;
    let mount = Mount::new(
        &request.path,
        &repo.path.to_string_lossy(),
        start.branch,
        start.commit,
        served,
        request.fetched,
        request.tracks.clone(),
    );
    Ok((mount, repo))
}

/// The name a bottle has its sidecar by, in its /etc/hosts.
pub const SIDECAR: &str = "sidecar";

/// The bottle may ssh to its sidecar, if it has one: a bottle that exists and is ready.
pub(super) fn plan_sidecar(
    sidecar: Option<&str>,
    existing: &BTreeMap<String, Bottle>,
) -> Result<Vec<SshGrant>, String> {
    let Some(target) = sidecar else {
        return Ok(Vec::new());
    };
    let Some(there) = existing.get(target) else {
        return Err(format!("no sidecar named {}", crate::quoted(target)));
    };
    if there.status != Made::Ready {
        return Err(format!("its sidecar, {target}, is {}", there.status));
    }
    Ok(vec![SshGrant {
        name: SIDECAR.into(),
        bottle: target.into(),
        id: there.id.clone(),
        address: services::ssh_address(0),
    }])
}

/// Create the bottle's machine on `image`, and set it up, its record in `owner`'s; roll it all back
/// on failure.
pub(super) fn bring_up(
    known: &Known,
    bottle: Bottle,
    mounted: &[Repo],
    restored: &[String],
    image: &builds::Image,
    owner: &Path,
) -> Result<Bottle, String> {
    // Never build on a name something else is using: rollback would then be cleaning up after it.
    let runner = runner_of(known.task(), &bottle)?;
    if crate::runner::left(&runner.name)
        .map_err(|e| e.to_string())?
        .contains_key(bottle.machine())
    {
        return Err(format!(
            "{} on runner {}, left there when its thread was taken over, is in the way: \
             `bottle runner attach {}` asks to delete it",
            bottle.machine(),
            runner.name,
            runner.name
        ));
    }
    if runner.state(bottle.machine())?.is_some() {
        return Err(format!(
            "a machine named {} already exists",
            bottle.machine()
        ));
    }
    make(&bottle, owner)?;
    let bottle = match run_machine(known, bottle.clone(), mounted, restored, image) {
        Ok(bottle) => bottle,
        Err(failure) => {
            crate::task::say!(
                known.task(),
                "bottles",
                "{}: creating failed, rolling back: {failure}",
                bottle.name
            );
            if let Err(cleanup) = delete(&known.undoing(), &bottle.name) {
                return Err(format!("{failure}; cleanup also failed: {cleanup}"));
            }
            return Err(failure);
        }
    };
    update(&bottle.name, |b| b.status = Made::Ready)
}

/// Where a checkout starts: a branch (the repo's, else origin's), else any commit; by default
/// origin's default branch, else what the repo has checked out.
pub(super) fn start_at(repo: &Repo, checkout: Option<&str>) -> Result<repos::Start, String> {
    let Some(checkout) = checkout else {
        return repos::default_start(repo);
    };
    if let Ok(commit) = repos::resolve_branch(repo, checkout) {
        return Ok(repos::Start {
            branch: Some(checkout.into()),
            commit,
        });
    }
    match bottle_git(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{checkout}^{{commit}}"),
        ],
        Some(&repo.path),
    ) {
        Ok(commit) => Ok(repos::Start {
            branch: None,
            commit,
        }),
        Err(_) => Err(format!(
            "{} has no branch or commit {}",
            repo.path.display(),
            crate::quoted(checkout)
        )),
    }
}

/// How many mounts too many a machine was asked for, if that's what `refusal`, bottle-vm's, says
/// (room_for, in its boot.rs): how many it has room for depends on where it runs and its image.
fn too_many(refusal: &str) -> Option<usize> {
    let (before, _) = refusal.split_once(" fewer mounts or disks")?;
    before.rsplit(' ').next()?.parse().ok()
}

/// Have the last `n` of the mounted ones fetched instead, as many as there are: their paths.
fn fetch_last(mounts: &mut [Mount], n: usize) -> Vec<String> {
    mounts
        .iter_mut()
        .rev()
        .filter(|m| m.objects.is_some())
        .take(n)
        .map(|m| {
            m.objects = None;
            m.path.clone()
        })
        .collect()
}

/// Create and start a fresh machine for the bottle on `image`, and set it up from scratch.
pub(super) fn run_machine(
    known: &Known,
    mut bottle: Bottle,
    mounted: &[Repo],
    restored: &[String],
    image: &builds::Image,
) -> Result<Bottle, String> {
    let runner = runner_of(known.task(), &bottle)?;
    // The bottle gets stand-ins, never credentials (see auth.rs), and no proxy: its flows are
    // decided as they open, by the policy its machine is made with.
    // Before what they need is mounted, or copied to a runner, so it has all of it, however they move.
    let mut refs = BTreeMap::new();
    for mount in &bottle.mounts {
        if mount.objects.is_some()
            && !restored.contains(&mount.path)
            && let Some(packed) = borrowed_refs(mount)?
        {
            refs.insert(mount.path.clone(), packed);
        }
    }
    loop {
        let mut mounts = Vec::new();
        for (repo, mount) in mounted.iter().zip(&bottle.mounts) {
            if let Some(objects) = &mount.objects {
                mounts.push(if runner.name == runners::LOCAL {
                    runner.mount(repo, objects)?
                } else {
                    let copying = format!("Copying {} to runner {}", repo.name, runner.name);
                    known
                        .task()
                        .step(&copying, || runner.mount(repo, objects))?
                });
            }
        }
        let made = known.task().step("Creating its machine", || {
            runner.create(
                Create {
                    name: bottle.machine(),
                    image,
                    mounts,
                    env: machine_env(&bottle.features, &bottle.permissions(), bottle.workdir())?,
                    memory_mib: Some(memory_mib(bottle.memory())?),
                    root_gib: bottle.spec.root_gib(),
                    nested: bottle.spec.nested,
                    // What bottle-runner's exec uses unless told, and what its ls shows.
                    user: Some(USER),
                    workdir: Some(bottle.workdir()),
                    labels: bottle.spec.labels.clone(),
                    disks: bottle.disks.clone(),
                },
                &network(&bottle)?,
            )
        });
        let Err(e) = made else { break };
        // As many are mounted as the machine has room for, the first ones first.
        let fetched = match too_many(&e) {
            Some(n) => fetch_last(&mut bottle.mounts, n),
            None => Vec::new(),
        };
        if fetched.is_empty() {
            return Err(e);
        }
        crate::log::log!(
            "bottles",
            "{}: no room to mount {}: fetched instead",
            bottle.name,
            fetched.join(", ")
        );
        // Without the objects, it hasn't what its refs are of until it's fetched them.
        refs.retain(|path, _| !fetched.contains(path));
        update(&bottle.name, |b| b.mounts = bottle.mounts.clone())?;
    }
    bottle = update(&bottle.name, |b| b.network_version = NETWORK)?;
    start_machine(known, &bottle)?;
    known.task().step("Setting it up", || {
        verify_contract(known.task(), &bottle)?;
        point_at_host(known.task(), &bottle)
    })?;
    let whole = bottle.mounts.iter().all(|m| restored.contains(&m.path));
    let checking_out = if whole {
        "Making way for its repos"
    } else {
        "Checking out its repos"
    };
    known.task().step(checking_out, || {
        init_mounts(known.task(), &bottle, &bottle.mounts, restored, &refs)
    })?;
    for grant in &bottle.ssh {
        known.task().step("Letting it into its sidecar", || {
            let_in(known, &bottle, grant)
        })?;
    }
    Ok(bottle)
}

/// Let the running bottle ssh to `sidecar`, made since it was, with `context` its creator's for
/// ~/BOTTLE.md from now on. It's as it was if that fails.
pub fn join(known: &Known, name: &str, sidecar: &str, context: &str) -> Result<(), String> {
    let before = super::get(name)?;
    let bottle = Bottle {
        ssh: plan_sidecar(Some(sidecar), &load()?)?,
        context: context.into(),
        ..before.clone()
    };
    let joined = known.task().step("Letting it into its sidecar", || {
        update(name, |b| {
            b.ssh = bottle.ssh.clone();
            b.context = bottle.context.clone();
        })?;
        known.serve.bind(binding(known.task(), &bottle)?)?;
        point_at_host(known.task(), &bottle)?;
        for grant in &bottle.ssh {
            let_in(known, &bottle, grant)?;
        }
        in_bottle(known.task(), &bottle, &sh(&write_context(&bottle)?))
    });
    if let Err(e) = joined {
        let known = &known.undoing();
        (|| {
            let before = update(name, |b| {
                b.ssh = before.ssh.clone();
                b.context = before.context.clone();
            })?;
            known.serve.bind(binding(known.task(), &before)?)
        })()
        .map_err(|undo| format!("{e}; putting {name} back also failed: {undo}"))?;
        return Err(e);
    }
    crate::log::log!("bottles", "{name}: may ssh to {sidecar}");
    Ok(())
}

/// Give the running bottle more repos, fetched without old files' contents if they're worked in
/// (`blobless`), as a machine's mounts are its for good. `context` is its creator's for ~/BOTTLE.md from
/// now on. It's as it was if that fails.
pub fn add_mounts(
    known: &Known,
    name: &str,
    requests: &[MountRequest],
    blobless: impl Fn(&str) -> bool,
    context: &str,
) -> Result<(), String> {
    let before = super::get(name)?;
    let mut mounts: Vec<Mount> = plan_mounts(requests)?.into_iter().map(|(m, _)| m).collect();
    for mount in &mut mounts {
        mount.objects = None;
        mount.blobless = blobless(&mount.path);
    }
    let paths: Vec<String> = mounts.iter().map(|m| q(&m.path)).collect();
    let paths = paths.join(" ");
    // The agent can have put something there itself, which isn't to be written over, or deleted.
    let taken = in_bottle(
        known.task(),
        &before,
        &sh(&format!(
            "for p in {paths}; do [ -z \"$(ls -A \"$p\" 2>/dev/null)\" ] || echo \"$p\"; done"
        )),
    )?;
    if !taken.is_empty() {
        return Err(format!(
            "there's something in the bottle already at {}",
            taken.lines().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut bottle = before.clone();
    bottle.mounts.extend(mounts.iter().cloned());
    bottle.context = context.into();
    let added = known.task().step("Fetching its repos", || {
        update(name, |b| {
            b.mounts = bottle.mounts.clone();
            b.context = bottle.context.clone();
        })?;
        known.serve.bind(binding(known.task(), &bottle)?)?;
        init_mounts(known.task(), &bottle, &mounts, &[], &BTreeMap::new())
    });
    if let Err(e) = added {
        let known = &known.undoing();
        (|| {
            let before = update(name, |b| {
                b.mounts = before.mounts.clone();
                b.context = before.context.clone();
            })?;
            known.serve.bind(binding(known.task(), &before)?)?;
            exec_setting_up(
                known.task(),
                &before,
                &sh(&format!("rm -rf {paths}")),
                "root",
            )
            .map(|_| ())
        })()
        .map_err(|undo| format!("{e}; putting {name} back also failed: {undo}"))?;
        return Err(e);
    }
    crate::log::log!("bottles", "{name}: given {paths}");
    Ok(())
}

/// The script that writes the bottle's ~/BOTTLE.md, as it is now.
fn write_context(bottle: &Bottle) -> Result<String, String> {
    Ok(format!(
        "printf '%s' {} > \"$HOME/{CONTEXT_FILE}\"",
        q(&context(bottle)?)
    ))
}

/// Let the bottle ssh to the one it's granted, as grant.name: its key let in there, that one's host
/// key known here.
pub(super) fn let_in(known: &Known, bottle: &Bottle, grant: &SshGrant) -> Result<(), String> {
    let there = ensure_running(known, &grant.bottle)?;
    let key = in_bottle(
        known.task(),
        bottle,
        &sh(&format!(
            "install -d -m 700 ~/.ssh && {{ test -f ~/.ssh/id_ed25519 || ssh-keygen -q -t ed25519 -N '' -f \
             ~/.ssh/id_ed25519 -C {USER}@{}; }} && cat ~/.ssh/id_ed25519.pub",
            bottle.name
        )),
    )?;
    let host_key = exec(
        known.task(),
        &there,
        &sh(
            "{ test -f /etc/ssh/ssh_host_ed25519_key || ssh-keygen -q -t ed25519 -N '' -f \
             /etc/ssh/ssh_host_ed25519_key; } && cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub",
        ),
        Some("root"),
        None,
    )?
    .trim()
    .to_string();
    // Modes set, not left to a umask: commands run in a machine get 0000, and sshd refuses keys
    // others can write.
    exec(
        known.task(),
        &there,
        &sh(
            "install -d -m 700 ~/.ssh && read -r key && touch ~/.ssh/authorized_keys && \
             chmod 600 ~/.ssh/authorized_keys && \
             { grep -qxF \"$key\" ~/.ssh/authorized_keys || echo \"$key\" >> ~/.ssh/authorized_keys; }",
        ),
        Some(USER),
        Some(&format!("{key}\n")),
    )?;
    exec(
        known.task(),
        bottle,
        // Its line for the name, whatever it said before: the others kept, as they are.
        &sh(&format!(
            "install -d -m 700 ~/.ssh && touch ~/.ssh/known_hosts && \
             {{ awk -v name={} '$1 != name' ~/.ssh/known_hosts; cat; }} > ~/.ssh/known_hosts.new && \
             chmod 600 ~/.ssh/known_hosts.new && mv ~/.ssh/known_hosts.new ~/.ssh/known_hosts",
            q(&grant.name)
        )),
        Some(USER),
        Some(&format!("{} {host_key}\n", grant.name)),
    )?;
    Ok(())
}

/// The config that has the branch at `path` track its namesake on `remote`, if it has a branch
/// and is asked to; the remote's branch needn't be there yet.
pub fn tracks(path: &str, branch: Option<&str>, remote: Option<&str>) -> Option<String> {
    let (branch, remote) = (branch?, remote?);
    let (p, b) = (q(path), q(branch));
    Some(format!(
        "git -C {p} config branch.{b}.remote {r} && git -C {p} config branch.{b}.merge refs/heads/{b}",
        r = q(remote)
    ))
}

/// What fetching each of `mount`'s remotes would give a checkout that borrows its repo's objects,
/// as its packed-refs: their branches, and the tags. None if it has to fetch them, as the objects
/// mounted may not be all of them: a shallow repo's.
///
/// A fetch of what's borrowed copies nothing, but git walks the history of every branch the checkout
/// hasn't to see that it's all there: 2.8 seconds for gradle's origin, and 0.9 for your own.
fn borrowed_refs(mount: &Mount) -> Result<Option<String>, String> {
    let repo = Repo::new("", &mount.repo);
    let objects = repos::objects_dir(&repo)?;
    if objects.with_file_name("shallow").exists() {
        return Ok(None);
    }
    // Each remote's branches in the repo, and its tags.
    let views: Vec<(&str, String, String)> = mount
        .remotes
        .iter()
        .map(|r| {
            let (heads, tags) = match (r.fetch.as_str(), r.fetch_namespace()) {
                (_, Some(namespace)) => {
                    let of = format!("refs/namespaces/{namespace}/refs");
                    (format!("{of}/heads/"), format!("{of}/tags/"))
                }
                (UPSTREAM, _) => ("refs/remotes/origin/".into(), "refs/tags/".into()),
                (view, _) => {
                    debug_assert_eq!(view, HEADS);
                    ("refs/heads/".into(), "refs/tags/".into())
                }
            };
            (r.name.as_str(), heads, tags)
        })
        .collect();
    let mut args = vec!["for-each-ref", "--format=%(objectname) %(refname)"];
    args.extend(views.iter().flat_map(|(_, h, t)| [h.as_str(), t.as_str()]));
    let listed = bottle_git(&args, Some(&repo.path))?;
    // By name, as "sorted" says. A tag two remotes have is the first's, as it would be fetched.
    let mut refs: BTreeMap<String, &str> = BTreeMap::new();
    for (name, heads, tags) in &views {
        for (commit, r) in listed.lines().filter_map(|l| l.split_once(' ')) {
            if let Some(branch) = r.strip_prefix(heads.as_str()) {
                if r != "refs/remotes/origin/HEAD" {
                    refs.insert(format!("refs/remotes/{name}/{branch}"), commit);
                }
            } else if let Some(tag) = r.strip_prefix(tags.as_str()) {
                refs.entry(format!("refs/tags/{tag}")).or_insert(commit);
            }
        }
    }
    let lines: String = refs.iter().map(|(r, c)| format!("{c} {r}\n")).collect();
    Ok(Some(format!("# pack-refs with: sorted \n{lines}")))
}

/// Check out each mount's branch or commit at its path, borrowing its mounted objects (or fetching
/// them), with its remotes, and what they have; then write the context.
///
/// Each path is made for genie (as root: it may be anywhere), and marked a safe directory for git,
/// whoever ends up owning it. Its branch tracks what its creator asked for (`tracks`), else
/// nothing.
///
/// One at a `restored` path is only made and marked: a snapshot is about to replace all that's there,
/// `.git` too, and checking out a big repo for that takes seconds.
///
/// `refs` are what the remotes have, by the paths of the mounts given them (borrowed_refs): the
/// others fetch.
pub(super) fn init_mounts(
    task: &Task,
    bottle: &Bottle,
    mounts: &[Mount],
    restored: &[String],
    refs: &BTreeMap<String, String>,
) -> Result<(), String> {
    let paths: Vec<String> = mounts.iter().map(|m| q(&m.path)).collect();
    let paths = paths.join(" ");
    if !paths.is_empty() {
        exec_setting_up(
            task,
            bottle,
            &sh(&format!("install -d -o {USER} -g {USER} {paths}")),
            "root",
        )
        .map_err(|e| format!("making {paths} failed: {e}"))?;
    }
    let mut script = vec!["set -e".to_string(), crate::timing::AT.into()];
    let at = |what: &str, path: &str| format!("at {}", q(&format!("{what} {path}")));
    // The script's stdin: the refs of each that needn't fetch, one after another.
    let mut input = String::new();
    for mount in mounts {
        script.push(format!(
            "git config --global --add safe.directory {}",
            q(&mount.path)
        ));
    }
    // Each that fetches is on its own, at once, the others checked out meanwhile: their stdin is the
    // script's, which what's in the background hasn't.
    let (fetching, borrowing): (Vec<&Mount>, Vec<&Mount>) = mounts
        .iter()
        .filter(|m| !restored.contains(&m.path))
        .partition(|m| m.objects.is_none());
    script.push("fetching=".into());
    for mount in fetching.into_iter().chain(borrowing) {
        let (path, commit) = (q(&mount.path), q(&mount.commit));
        let background = mount.objects.is_none();
        if background {
            script.push("(".into());
        }
        script.push("at".into());
        let point_head = match &mount.branch {
            Some(branch) => {
                let branch = q(branch);
                script.push(format!("git init -q -b {branch} {path}"));
                format!("update-ref refs/heads/{branch} {commit}")
            }
            None => {
                script.push(format!("git init -q {path}"));
                format!("update-ref --no-deref HEAD {commit}")
            }
        };
        let checkout = [
            format!("git -C {path} {point_head}"),
            // On every core: half the time, for a big repo. git writes a small one's on one.
            format!("git -C {path} -c checkout.workers=0 reset -q --hard"),
        ];
        // Borrowing its objects, it's checked out at once; fetching them, once they're here.
        if let Some(objects) = &mount.objects {
            script.push(format!(
                "echo {} > {path}/.git/objects/info/alternates",
                q(objects)
            ));
            script.extend(checkout.clone());
            script.push(at("checking out", &mount.path));
        }
        // What's left out is asked of the remotes in this order. All have it, and the user's own
        // branches are served without fetching the upstream first.
        let mut remotes: Vec<&Remote> = mount.remotes.iter().collect();
        if mount.blobless {
            remotes.sort_by_key(|r| r.fetch != HEADS);
        }
        let names: Vec<&str> = remotes.iter().map(|r| r.name.as_str()).collect();
        for name in &names {
            script.push(format!(
                "git -C {path} remote add {name} {}",
                q(&mount.url(name))
            ));
        }
        if names.contains(&ORIGIN) {
            script.push(format!(
                "git -C {path} config checkout.defaultRemote {ORIGIN}"
            ));
        }
        let fetched: &[&Remote] = match refs.get(&mount.path) {
            Some(packed) => {
                script.push(format!(
                    "head -c {} > {path}/.git/packed-refs",
                    packed.len()
                ));
                script.push(at("writing the remotes' refs in", &mount.path));
                input.push_str(packed);
                &[]
            }
            None => &remotes,
        };
        // One at a time, as --multiple would, so each is timed. Your repo's upstream as your repo has
        // it: any later fetch has your repo fetch first, which a new bottle needn't wait for.
        for remote in fetched {
            let name = &remote.name;
            let how = if remote.fetch == UPSTREAM {
                format!(
                    " -c http.extraHeader={}",
                    q(&format!("{NO_FETCH_THROUGH}: 1"))
                )
            } else {
                String::new()
            };
            let filter = if mount.blobless {
                " --filter=blob:none"
            } else {
                ""
            };
            script.push(format!("git -C {path}{how} fetch -q{filter} {name}"));
            script.push(at(&format!("fetching {name} in"), &mount.path));
        }
        if mount.objects.is_none() {
            script.extend(checkout);
            script.push(at("checking out", &mount.path));
        }
        if let Some(tracking) = tracks(
            &mount.path,
            mount.branch.as_deref(),
            mount.tracks.as_deref(),
        ) {
            script.push(tracking);
        }
        if background {
            script.push(") &\nfetching=\"$fetching $!\"".into());
        }
    }
    // Any that failed fails the script.
    script.push("for pid in $fetching; do wait \"$pid\"; done".into());
    script.push(write_context(bottle)?);
    let checked_out = if paths.is_empty() {
        "nothing".to_string()
    } else {
        paths.clone()
    };
    exec(
        task,
        bottle,
        &sh(&script.join("\n")),
        Some(USER),
        Some(&input),
    )
    .map(|said| crate::timing::inside(&said))
    .map_err(|e| format!("checking out {checked_out} failed: {e}"))
}
