//! The path that runs this curate, which the hooks curate installs name.

use std::ffi::OsString;

/// What names this curate to whatever runs it later, such as a hook. A dev install's shim
/// (bin/curate) builds the binary and runs it, and sets this to itself, so that hooks run the
/// shim and get a fresh build. A distribution's binary leaves it unset and names itself.
pub const VARIABLE: &str = "CURATE_EXECUTABLE";

pub fn path() -> OsString {
    std::env::var_os(VARIABLE)
        .filter(|path| !path.is_empty())
        .or_else(|| std::env::current_exe().ok().map(Into::into))
        .unwrap_or_else(|| "curate".into())
}
