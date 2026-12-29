//! What bottle-disk's store needs of machines: where it is, $BOTTLE_VM_HOME/disks, and which disks
//! they have mounted. Its commands are the store's own, for whoever has both.

use std::io;

use bottle_disk::store::{InUse, Store, User};

use crate::machine;

/// The store of the disks machines here mount.
pub fn store() -> Store {
    Store::new(crate::home().join("disks"))
}

/// The disks machines have mounted, running or not, by name. For what's to be done to one, asked
/// once it's held (see bottle_disk's store).
pub fn in_use() -> io::Result<InUse> {
    Ok(machine::mounted_disks()?
        .into_iter()
        .map(|(disk, (machine, _))| {
            let user = User {
                by: format!("machine {machine}"),
                running: machine::is_running(&machine),
            };
            (disk, user)
        })
        .collect())
}
