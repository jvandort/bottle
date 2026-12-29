//! A disk copied: shared with the original until either is written to, where the filesystem can
//! (APFS, Btrfs, XFS), else what's used of it alone, so the copy is as sparse as it was.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use rustix::io::Errno;

/// Copies the disk `from` to `to`, which isn't there yet.
pub fn disk(from: &Path, to: &Path) -> io::Result<()> {
    let source = File::open(from)?;
    if shared(&source, to)? {
        return Ok(());
    }
    used(&source, &File::create_new(to)?)
}

/// Makes `to` a copy that shares `source`'s blocks; false, and nothing's there, if it can't be.
#[cfg(target_os = "macos")]
fn shared(source: &File, to: &Path) -> io::Result<bool> {
    use rustix::fs::{CWD, CloneFlags, fclonefileat};
    match fclonefileat(source, CWD, to, CloneFlags::empty()) {
        Ok(()) => Ok(true),
        Err(Errno::EXIST) => Err(Errno::EXIST.into()),
        Err(_) => Ok(false),
    }
}

#[cfg(not(target_os = "macos"))]
fn shared(source: &File, to: &Path) -> io::Result<bool> {
    let copy = File::create_new(to)?;
    if rustix::fs::ioctl_ficlone(&copy, source).is_ok() {
        return Ok(true);
    }
    std::fs::remove_file(to)?;
    Ok(false)
}

/// Copies what `source` has data in, leaving its holes holes.
fn used(mut source: &File, mut to: &File) -> io::Result<()> {
    let bytes = source.metadata()?.len();
    to.set_len(bytes)?;
    for (data, hole) in extents(source, bytes)? {
        source.seek(SeekFrom::Start(data))?;
        to.seek(SeekFrom::Start(data))?;
        if io::copy(&mut source.take(hole - data), &mut to)? != hole - data {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

/// The stretches of `file`'s first `size` bytes that have data, start to end, by SEEK_DATA and
/// SEEK_HOLE: all of it, where the filesystem can't say.
pub fn extents(file: &File, size: u64) -> io::Result<Vec<(u64, u64)>> {
    use rustix::fs::{SeekFrom as At, seek};
    let mut found = Vec::new();
    let mut at = 0;
    while at < size {
        let data = match seek(file, At::Data(at)) {
            Ok(data) => data,
            // Nothing but a hole is left.
            Err(Errno::NXIO) => break,
            Err(Errno::INVAL) if at == 0 => return Ok(vec![(0, size)]),
            Err(e) => return Err(e.into()),
        };
        let hole = seek(file, At::Hole(data))?.min(size);
        found.push((data, hole));
        at = hole;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{FileExt, MetadataExt};

    use super::*;

    #[test]
    fn a_copy_is_the_same_as_sparse_and_its_own() {
        let dir = std::env::temp_dir().join(format!("bottle-copy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (from, to, by_hand) = (dir.join("a"), dir.join("b"), dir.join("c"));
        const BYTES: u64 = 1 << 30;
        let file = File::create_new(&from).unwrap();
        file.set_len(BYTES).unwrap();
        let written = [(0, "first"), (300 << 20, "middle"), (BYTES - 4, "last")];
        for (at, text) in written {
            file.write_all_at(text.as_bytes(), at).unwrap();
        }
        disk(&from, &to).unwrap();
        // As where nothing can be shared, whatever this machine's filesystem can.
        used(&file, &File::create_new(&by_hand).unwrap()).unwrap();
        for copy in [&to, &by_hand] {
            let copied = File::open(copy).unwrap();
            assert_eq!(copied.metadata().unwrap().len(), BYTES);
            assert!(copied.metadata().unwrap().blocks() * 512 < 16 << 20);
            for (at, text) in written {
                let mut read = vec![0; text.len()];
                copied.read_exact_at(&mut read, at).unwrap();
                assert_eq!(read, text.as_bytes());
            }
        }
        File::options()
            .write(true)
            .open(&to)
            .unwrap()
            .write_all_at(b"other", 0)
            .unwrap();
        let mut read = [0; 5];
        file.read_exact_at(&mut read, 0).unwrap();
        assert_eq!(&read, b"first");
        assert!(disk(&from, &to).is_err()); // never over what's there
        fs::remove_dir_all(&dir).unwrap();
    }
}
