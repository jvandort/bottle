//! What bottle needs of the kernel its VMs boot (xtask/kernel, built from source), against a real
//! bottle-runner and the kernel its distribution ships: only with `cargo xtask test --vm`
//! (harness::real_bottle_runner). Each check is something a bottle relies on that boots without it,
//! so the kernel's config can't lose it unnoticed: file watchers, Landlock, compaction, free memory
//! given back to this machine, and a clock that keeps time. Run it after changing the kernel's
//! config.
//!
//! One test, its checks in order, on one alpine machine made for it and deleted after, its
//! BOTTLE_VM_HOME a temporary directory.

mod harness;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The machine's memory, in MiB, and how much of it the memory check fills.
const MEM_MIB: u64 = 1024;
const FILLED_MIB: u64 = 512;

/// The machine, deleted with its home when dropped.
struct Guest {
    cli: PathBuf,
    home: PathBuf,
    machine: String,
}

impl Guest {
    /// bottle-runner with `args`: its stdout, or a panic with what it said.
    fn ok(&self, args: &[&str]) -> String {
        let out = Command::new(&self.cli)
            .args(args)
            .env("BOTTLE_VM_HOME", &self.home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "bottle-runner {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `script`, run by sh in the machine as root: its stdout.
    fn sh(&self, script: &str) -> String {
        self.ok(&["vm", "exec", &self.machine, "--", "sh", "-c", script])
    }

    /// How much of this machine's memory the VM's process has, in MiB.
    fn rss_mib(&self) -> u64 {
        // Where bottle-runner keeps the process's pid (vm/machine/src/lifecycle.rs).
        let pid = self
            .home
            .join("krun/machines")
            .join(&self.machine)
            .join("pid");
        let pid = fs::read_to_string(&pid).unwrap();
        let out = Command::new("ps")
            .args(["-o", "rss=", "-p", pid.trim()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .unwrap()
            / 1024
    }

    /// How far the guest's clock is ahead of this machine's, in milliseconds, read where an exec
    /// came back quickly enough to say.
    fn offset_ms(&self) -> f64 {
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs_f64()
        };
        for _ in 0..10 {
            let before = now();
            // busybox's date counts whole seconds, and its adjtimex microseconds.
            let said = self.sh("adjtimex");
            let after = now();
            if after - before > 0.05 {
                continue;
            }
            let field = |name: &str| -> f64 {
                said.lines()
                    .find_map(|l| l.trim().strip_prefix(name))
                    .unwrap_or_else(|| panic!("no {name} in adjtimex's {said}"))
                    .trim()
                    .parse()
                    .unwrap()
            };
            let guest = field("time.tv_sec:") + field("time.tv_usec:") / 1e6;
            return (guest - (before + after) / 2.0) * 1000.0;
        }
        panic!("no exec came back within 50 ms in 10 tries");
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let _ = Command::new(&self.cli)
            .args(["vm", "delete", &self.machine, "-f"])
            .env("BOTTLE_VM_HOME", &self.home)
            .output();
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// Waits until `done`, for up to `secs` seconds.
fn within(secs: u64, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn the_guest_kernel_has_what_bottle_needs() {
    let Some(cli) = harness::real_bottle_runner() else {
        return;
    };
    let home = std::env::temp_dir().join(format!("guest-kernel-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let g = Guest {
        cli,
        home,
        machine: "guest-kernel".into(),
    };
    g.ok(&["oci", "pull", "alpine", "alpine", "--size", "8"]);
    g.ok(&[
        "disk", "create", &g.machine, "--size", "8", "--parent", "alpine",
    ]);
    let disk = format!("{}:/", g.machine);
    let mem = MEM_MIB.to_string();
    g.ok(&[
        "vm", "create", &g.machine, "--disk", &disk, "--cpus", "2", "--mem", &mem,
    ]);
    g.ok(&["vm", "start", &g.machine]);

    inotify(&g);
    landlock(&g);
    compaction(&g);
    free_memory_goes_back(&g);
    the_clock_keeps_time(&g);
}

/// File watchers (dev servers' reloads, editors, cargo-watch) are told of changes: inotify.
fn inotify(g: &Guest) {
    let said = g.sh(
        "mkdir -p /watched; inotifyd - /watched:n & sleep 1; touch /watched/new; sleep 1; kill $!",
    );
    assert!(said.contains("new"), "inotifyd saw nothing: {said:?}");
}

/// Landlock is there for programs to restrict themselves with. The kernel says so as it starts.
fn landlock(g: &Guest) {
    let said = g.sh("dmesg");
    assert!(
        said.contains("landlock: Up and running."),
        "no Landlock in the kernel's log"
    );
}

/// The guest's memory is compacted, so what's free is in the whole 2 MiB blocks free page reporting
/// gives back: upkeep (vm/machine's upkeep.rs) asks for it in the background and every round.
fn compaction(g: &Guest) {
    within(
        30,
        "upkeep never set compaction_proactiveness to 100",
        || {
            g.sh("cat /proc/sys/vm/compaction_proactiveness 2>&1")
                .trim()
                == "100"
        },
    );
    g.sh("echo 1 > /proc/sys/vm/compact_memory");
}

/// Memory the guest used and freed is this machine's again (free page reporting, through the
/// balloon): what a build took doesn't stay the VM's until it stops.
fn free_memory_goes_back(g: &Guest) {
    let before = g.rss_mib();
    let fill = format!(
        "mkdir -p /filled && mount -t tmpfs -o size={}m tmpfs /filled && \
         dd if=/dev/urandom of=/filled/data bs=1M count={FILLED_MIB} 2>/dev/null",
        FILLED_MIB + 64
    );
    g.sh(&fill);
    let filled = g.rss_mib();
    assert!(
        filled >= before + FILLED_MIB * 3 / 4,
        "the VM had {before} MiB, and {filled} MiB with {FILLED_MIB} MiB filled"
    );
    g.sh("rm /filled/data && umount /filled");
    within(
        30,
        &format!("the VM kept what the guest freed: {before} MiB before, {filled} MiB filled"),
        || g.rss_mib() <= before + FILLED_MIB / 4,
    );
}

/// The guest's clock keeps the host's time with every CPU busy, without upkeep setting it again:
/// on x86_64, through kvm-clock. Without it the guest gained about 60 ms a minute (tsc-early).
/// Where the clock starts is upkeep's, not the kernel's: busybox's date, which upkeep sets it with
/// on alpine, takes whole seconds, so it starts up to a second off.
fn the_clock_keeps_time(g: &Guest) {
    let start = g.offset_ms();
    g.sh("for i in 1 2; do timeout 60 sh -c 'while :; do :; done' & done; wait");
    let drift = g.offset_ms() - start;
    assert!(
        drift.abs() < 20.0,
        "the guest's clock moved {drift:+.1} ms against the host's in a busy minute"
    );
}
