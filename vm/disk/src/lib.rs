//! The disks machines boot from and mount: ext4 files, kept by name with their parents and labels
//! (store), made empty (mke2fs), copied (copy), sent elsewhere as a stream (stream), and looked at
//! without mounting them (clean). What's on them is written in a VM, never here.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

pub mod copy;
pub mod mke2fs;
pub mod store;
pub mod stream;

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// Whether the filesystem on `disk` was made clean by what last wrote it: its journal has nothing
/// left to replay. One whose VM was killed isn't, and what's in it may be half written.
pub fn clean(disk: &Path) -> io::Result<bool> {
    // The superblock, and in it s_magic and s_feature_incompat, whose RECOVER bit ext4 sets while
    // it's mounted to write.
    const SUPERBLOCK: u64 = 1024;
    const RECOVER: u32 = 0x4;
    let what = |e: io::Error| other(format!("{}: {e}", disk.display()));
    let file = File::open(disk).map_err(what)?;
    let (mut magic, mut incompat) = ([0; 2], [0; 4]);
    file.read_exact_at(&mut magic, SUPERBLOCK + 0x38)
        .map_err(what)?;
    file.read_exact_at(&mut incompat, SUPERBLOCK + 0x60)
        .map_err(what)?;
    if u16::from_le_bytes(magic) != 0xEF53 {
        return Err(other(format!("{} isn't an ext4 disk", disk.display())));
    }
    Ok(u32::from_le_bytes(incompat) & RECOVER == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_clean_unless_its_journal_has_something_to_replay() {
        let path = std::env::temp_dir().join(format!("bottle-clean-{}", std::process::id()));
        let mut disk = vec![0u8; 4096];
        std::fs::write(&path, &disk).unwrap();
        assert!(clean(&path).is_err());
        disk[1024 + 0x38..][..2].copy_from_slice(&[0x53, 0xEF]);
        disk[1024 + 0x60] = 0x42;
        std::fs::write(&path, &disk).unwrap();
        assert!(clean(&path).unwrap());
        disk[1024 + 0x60] |= 0x4;
        std::fs::write(&path, &disk).unwrap();
        assert!(!clean(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
    }
}
