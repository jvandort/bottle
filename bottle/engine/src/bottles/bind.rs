//! What bottle serve makes of the bottles' records, to answer them.

use std::path::{Path, PathBuf};

use crate::control::{self, Bind, Served};
use crate::repos::{self, Repo};
use crate::runners;
use crate::zones;

use super::record::Made;
use super::{Bottle, Mount, load};

/// The git dir of a mount's repo, which its remotes are served from; None if it's gone.
pub fn git_dir(mount: &Mount) -> Option<PathBuf> {
    repos::objects_dir(&Repo::new("", &mount.repo))
        .ok()
        .and_then(|o| o.parent().map(Path::to_path_buf))
}

/// What bottle serve makes of the bottle's record: all it needs of it.
fn binding(bottle: &Bottle) -> Bind {
    let first = || bottle.mounts.first().map(|m| PathBuf::from(&m.repo));
    let zone = bottle.zone.clone().or_else(first);
    Bind {
        bottle: bottle.name.clone(),
        machine: bottle.machine().into(),
        runner: bottle.runner.clone(),
        id: bottle.id.clone(),
        repos: bottle
            .mounts
            .iter()
            .map(|m| Served {
                git_dir: git_dir(m),
                remotes: m.remotes.clone(),
                at: m.at.clone(),
            })
            .collect(),
        features: bottle.features.clone(),
        permissions: bottle.permissions(),
        labels: bottle.spec.labels.clone(),
        repo: zone.as_ref().map(|path| {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        }),
        // The broker's isn't a repo of yours, and reaches them all.
        path: match bottle.name.as_str() {
            zones::BROKER => Some("/".into()),
            _ => zone,
        },
        ssh: bottle
            .ssh
            .iter()
            .map(|g| control::Grant {
                name: g.name.clone(),
                bottle: g.bottle.clone(),
                id: g.id.clone(),
                address: g.address.clone(),
            })
            .collect(),
    }
}

/// The bottles bottle serve is to answer, as their records say: those being made, and those made,
/// wherever they run, but on a runner detached (turned off), stopped by `bottle stop`, or broken
/// (being deleted, or left so by a delete). bottle serve reads these as it starts, and again as it's
/// asked to sync.
pub fn bindings() -> Result<Vec<Bind>, String> {
    let detached = runners::registered()?;
    Ok(load()?
        .values()
        .filter(|bottle| {
            let off = bottle.runner != runners::LOCAL
                && detached.get(&bottle.runner).copied().unwrap_or(false);
            matches!(bottle.status, Made::Creating | Made::Ready) && !off && !bottle.stopped
        })
        .map(binding)
        .collect())
}
