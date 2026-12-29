//! Ctrl-C, as the terminal's program has it: recorded, so what bottle is doing stops at its next step
//! and is undone (task.rs), rather than dying of it between two. The terminal sends it to whatever
//! bottle is running at the time too, a bottle-runner or a git, which dies of it. A command
//! interrupted exits 130.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

/// Whether it came: this process's, as a signal is.
static INTERRUPTED: LazyLock<Arc<AtomicBool>> = LazyLock::new(Arc::default);

/// Ctrl-C (and SIGTERM) recorded, from now on, not dying of. A program this process runs gets them
/// as they are: a handler isn't inherited across exec.
pub(super) fn install() {
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        let _ = signal_hook::flag::register(signal, flag());
    }
}

/// What's set once it came, for a Task to stop by.
pub(super) fn flag() -> Arc<AtomicBool> {
    INTERRUPTED.clone()
}

/// Whether this command was interrupted.
pub(super) fn happened() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// An interruption forgotten: one that ended a prompt (prompt::input), not the command.
pub(super) fn forget() {
    INTERRUPTED.store(false, Ordering::Relaxed);
}
