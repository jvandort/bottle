//! Sizes and times, as bottle says them.

use std::time::{SystemTime, UNIX_EPOCH};

/// `size` bytes: 1.5K, say.
pub fn human_size(size: u64) -> String {
    for (unit, scale) in [("G", 1u64 << 30), ("M", 1 << 20), ("K", 1 << 10)] {
        if size >= scale {
            return format!("{:.1}{unit}", size as f64 / scale as f64);
        }
    }
    format!("{size}B")
}

/// How long ago `when`, in seconds, was: 2h ago, say.
pub fn ago(when: f64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let seconds = (now - when).max(0.0) as u64;
    for (unit, size) in [("d", 86400), ("h", 3600), ("m", 60)] {
        if seconds >= size {
            return format!("{}{unit} ago", seconds / size);
        }
    }
    "just now".into()
}
