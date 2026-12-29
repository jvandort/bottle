//! The git hooks bottle has git run for a push, as scripts in bottle's home that run this program's
//! `hook` (hook.rs), which goes by pushes.rs's rules: a bottle's push's (hooks_dir), and a thread's
//! lane remote's (lanes.rs).

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The hooks bottle serve has receive-pack run: in bottle's home, scripts that run this program,
/// written once a process (this program may have moved since the last one).
pub fn hooks_dir() -> io::Result<PathBuf> {
    static WRITTEN: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    WRITTEN
        .get_or_init(|| {
            write(
                &crate::home().join("hooks"),
                &[
                    ("pre-receive", "pre-receive"),
                    ("post-receive", "post-receive"),
                ],
            )
            .map_err(|e| e.to_string())
        })
        .clone()
        .map_err(io::Error::other)
}

/// Git's `hooks` in `dir`, each (the hook, this program's `hook` command it is) a script that runs
/// this program as that command.
pub fn write(dir: &Path, hooks: &[(&str, &str)]) -> io::Result<PathBuf> {
    let me = crate::machines::me();
    fs::create_dir_all(dir)?;
    for (hook, command) in hooks {
        let script = format!(
            "#!/bin/sh\n# bottle's (hook.rs).\nexec '{}' hook {command}\n",
            me.replace('\'', r"'\''")
        );
        // Whole or not at all: a push may be running the one there.
        let partial = dir.join(format!(".{hook}.{}", std::process::id()));
        fs::write(&partial, script)?;
        fs::set_permissions(&partial, fs::Permissions::from_mode(0o755))?;
        fs::rename(&partial, dir.join(hook))?;
    }
    Ok(dir.to_path_buf())
}
