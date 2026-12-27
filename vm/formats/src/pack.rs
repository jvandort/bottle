//! A directory, as a build's steps are given it (image.rs's Context): a tar that's the same whenever
//! what's in the directory is.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Everything under `dir`, sorted, each as its path in it, its metadata and its path.
fn walk(dir: &Path) -> io::Result<Vec<(PathBuf, fs::Metadata, PathBuf)>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        let at = dir.join(&rel);
        let entries =
            fs::read_dir(&at).map_err(|e| io::Error::other(format!("{}: {e}", at.display())))?;
        for entry in entries {
            let entry = entry?;
            let child = rel.join(entry.file_name());
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                pending.push(child.clone());
            }
            found.push((child, meta, entry.path()));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// A tar of what's in `dir`: root's, whether each is executable and nothing else of its
/// mode, and no times, so the same content is the same tar.
pub fn pack(dir: &Path) -> io::Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    for (rel, meta, path) in walk(dir)? {
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(0);
        let executable = meta.permissions().mode() & 0o111 != 0;
        header.set_mode(if meta.is_dir() || executable {
            0o755
        } else {
            0o644
        });
        if meta.is_dir() {
            header.set_entry_type(tar::EntryType::Directory);
            tar.append_data(&mut header, &rel, io::empty())?;
        } else if meta.file_type().is_symlink() {
            header.set_entry_type(tar::EntryType::Symlink);
            tar.append_link(&mut header, &rel, fs::read_link(&path)?)?;
        } else {
            let content = fs::read(&path)
                .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
            header.set_size(content.len() as u64);
            tar.append_data(&mut header, &rel, content.as_slice())?;
        }
    }
    tar.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tar_is_of_whats_in_a_directory_not_where_it_is_or_whose() {
        let base = std::env::temp_dir().join(format!("bottle-context-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        for dir in [&a, &b] {
            fs::create_dir_all(dir.join("sub")).unwrap();
            fs::write(dir.join("sub/f"), "same").unwrap();
            std::os::unix::fs::symlink("sub/f", dir.join("l")).unwrap();
        }
        fs::set_permissions(b.join("sub/f"), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(pack(&a).unwrap(), pack(&b).unwrap());
        fs::set_permissions(b.join("sub/f"), fs::Permissions::from_mode(0o700)).unwrap();
        let executable = pack(&b).unwrap();
        assert_ne!(pack(&a).unwrap(), executable);
        fs::write(b.join("sub/f"), "different").unwrap();
        assert_ne!(pack(&b).unwrap(), executable);

        let packed = pack(&a).unwrap();
        let names: Vec<String> = tar::Archive::new(packed.as_slice())
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().display().to_string())
            .collect();
        assert_eq!(names, ["l", "sub", "sub/f"]);
        fs::remove_dir_all(&base).unwrap();
    }
}
