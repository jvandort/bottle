//! Asking the person things, when there's a person to ask.

use std::io::IsTerminal;

/// Whether there's a person here to answer a question, on a terminal a list can be drawn on.
/// Anywhere else the answer is a flag.
pub fn interactive() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && !term.is_empty()
        && term != "dumb"
}
