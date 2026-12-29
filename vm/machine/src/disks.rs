//! Which of the store's disks (disk_store) machines have mounted. What's done to a disk is the
//! store's own, for whoever has both.

use std::collections::BTreeMap;
use std::{fs, io};

use bottle_disk::store::{InUse, User};

use crate::lifecycle::Machine;
use crate::machines;

/// The disks machines have mounted, running or not, by name. For what's to be done to one, asked
/// once it's held (see bottle_disk's store).
pub fn in_use() -> io::Result<InUse> {
    Ok(mounted()?
        .into_iter()
        .map(|(disk, (machine, _))| {
            let user = User {
                running: Machine::new(&machine).is_ok_and(|m| m.running()),
                by: format!("machine {machine}"),
            };
            (disk, user)
        })
        .collect())
}

/// The disks mounted in machines, running or not, their roots too: each one's machine and where
/// it's mounted there, by the disk's name.
pub fn mounted() -> io::Result<BTreeMap<String, (String, String)>> {
    let mut mounted = BTreeMap::new();
    let Ok(entries) = fs::read_dir(machines()) else {
        return Ok(mounted);
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(String::from) else {
            continue;
        };
        if let Ok(machine) = Machine::new(&name)
            && machine.exists()
        {
            for (target, disk) in machine.config()?.disks {
                mounted.insert(disk, (name.clone(), target));
            }
        }
    }
    Ok(mounted)
}
