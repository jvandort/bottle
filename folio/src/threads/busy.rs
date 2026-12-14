//! Whether a bottle is busy, so an idle snapshot doesn't disturb what it's running, such as a
//! benchmark in the background that no hook tells folio of.
//!
//! The bottle's /proc/stat is read, and read again a sample later, for up to three samples. A sample
//! is a hit when any one core was busy (not idle, nor waiting on I/O) more than half of it. Two hits
//! in a row are busy, and anything else isn't. Reading stops as soon as the answer is known, so two
//! misses in a row, or a hit then a miss, end it, since two hits in a row can't follow within three.
//!
//! A hit needn't be the same core each time, so a busy thread that moves between cores still counts.
//! The counters are the guest's, in its own clock ticks, so how long an exec takes to start doesn't
//! change the answer.

use std::time::Duration;

/// How long each sample is, 5 seconds of IDLE's 15 minutes (and shorter in tests).
pub fn sample() -> Duration {
    crate::activity::idle() / 180
}

/// The most samples read, and the hits in a row that are busy.
const SAMPLES: usize = 3;
const IN_A_ROW: usize = 2;

/// A core busy more than this share of a sample is a hit.
const HIT: f64 = 0.5;

/// Whether the samples so far settle it. Some(busy) if they do, and None if another's needed.
pub fn settled(hits: &[bool]) -> Option<bool> {
    let run = hits.iter().rev().take_while(|h| **h).count();
    if run >= IN_A_ROW {
        return Some(true);
    }
    // The hits it could still get, the last run's and the samples left, aren't enough.
    if run + (SAMPLES - hits.len()) < IN_A_ROW {
        return Some(false);
    }
    None
}

/// Each core's busy ticks and all its ticks, from /proc/stat's `cpuN` lines (not the `cpu` total).
pub fn cores(stat: &str) -> Vec<(u64, u64)> {
    stat.lines()
        .filter(|l| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit))
        .map(|l| {
            // The fields are user nice system idle iowait irq softirq steal. Guest time is in user.
            let ticks: Vec<u64> = l
                .split_whitespace()
                .skip(1)
                .take(8)
                .map(|t| t.parse().unwrap_or(0))
                .collect();
            let all: u64 = ticks.iter().sum();
            let resting = ticks.get(3).unwrap_or(&0) + ticks.get(4).unwrap_or(&0);
            (all - resting.min(all), all)
        })
        .collect()
}

/// Whether any core was busy more than HIT of the time between two reads of /proc/stat.
pub fn hit(before: &str, after: &str) -> bool {
    cores(before)
        .iter()
        .zip(cores(after))
        .any(|((busy0, all0), (busy1, all1))| {
            let all = all1.saturating_sub(*all0);
            all > 0 && busy1.saturating_sub(*busy0) as f64 > HIT * all as f64
        })
}

/// Whether the bottle is busy, read by `read` (its /proc/stat, now), `wait` between reads.
pub fn busy(
    mut read: impl FnMut() -> Result<String, String>,
    mut wait: impl FnMut(),
) -> Result<bool, String> {
    let mut hits = Vec::new();
    let mut before = read()?;
    loop {
        if let Some(busy) = settled(&hits) {
            return Ok(busy);
        }
        wait();
        let after = read()?;
        hits.push(hit(&before, &after));
        before = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decided(samples: &str) -> (bool, usize) {
        let hits: Vec<bool> = samples.chars().map(|c| c == 'H').collect();
        let mut seen = 0;
        loop {
            if let Some(busy) = settled(&hits[..seen]) {
                return (busy, seen);
            }
            seen += 1;
        }
    }

    #[test]
    fn two_hits_in_a_row_are_busy_and_it_stops_once_its_known() {
        assert_eq!(decided("MM"), (false, 2));
        assert_eq!(decided("MHH"), (true, 3));
        assert_eq!(decided("MHM"), (false, 3));
        assert_eq!(decided("HM"), (false, 2));
        assert_eq!(decided("HH"), (true, 2));
    }

    /// /proc/stat with a core per (busy, idle) pair, and its iowait half the idle given.
    fn stat(cores: &[(u64, u64)]) -> String {
        let mut text = String::from("cpu  1 2 3 4 5 6 7 8 9 10\n");
        for (n, (busy, idle)) in cores.iter().enumerate() {
            text += &format!(
                "cpu{n} {} 0 {} {} {} 0 0 0 0 0\n",
                busy / 2,
                busy - busy / 2,
                idle - idle / 2,
                idle / 2
            );
        }
        text + "intr 1 2 3\nctxt 5\n"
    }

    #[test]
    fn a_hit_is_any_one_core_busy_more_than_half_the_sample() {
        let before = stat(&[(100, 100), (100, 100)]);
        // One core 60% busy, the other at rest.
        assert!(hit(&before, &stat(&[(160, 140), (100, 200)])));
        // Both at 40%: a core-and-a-bit in all, but neither over half.
        assert!(!hit(&before, &stat(&[(140, 160), (140, 160)])));
        // Waiting on I/O is at rest.
        assert!(!hit(&before, &stat(&[(100, 200), (100, 200)])));
        // Exactly half isn't over it.
        assert!(!hit(&before, &stat(&[(150, 150), (100, 200)])));
    }

    #[test]
    fn it_reads_until_its_settled() {
        let windows = [(10, 90), (90, 10), (90, 10)];
        let mut reads = 0;
        let mut at = (0, 0);
        let busy = busy(
            || {
                if reads > 0 {
                    let (b, i) = windows[reads - 1];
                    at = (at.0 + b, at.1 + i);
                }
                reads += 1;
                Ok(stat(&[at, (0, 100 * reads as u64)]))
            },
            || {},
        )
        .unwrap();
        assert!(busy);
        assert_eq!(reads, 4);
    }
}
