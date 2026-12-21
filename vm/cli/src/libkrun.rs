//! What bottle-vm needs around libkrun's Rust API that libkrun doesn't give: its log, written to
//! stderr, and the most vCPUs the hypervisor gives a VM, which libkrun 2 no longer says. The only
//! `unsafe` for libkrun is here.

use std::fmt::Display;
use std::io;

/// A libkrun error as an io::Error: what failed, and why.
pub fn error<E: Display>(what: &str) -> impl FnOnce(E) -> io::Error + '_ {
    move |e| io::Error::other(format!("{what}: {e}"))
}

/// libkrun's log, on stderr, at `level`: from 0 (off) to 5 (trace), as libkrun 1 numbered them.
pub fn set_log_level(level: u32) {
    let filter = match level {
        0 => log::LevelFilter::Off,
        1 => log::LevelFilter::Error,
        2 => log::LevelFilter::Warn,
        3 => log::LevelFilter::Info,
        4 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    if log::set_logger(&Stderr).is_ok() {
        log::set_max_level(filter);
    }
}

struct Stderr;

impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

/// This process's stdin, stdout and stderr, for as long as it runs, as libkrun borrows them.
pub fn stdio() -> [std::os::fd::BorrowedFd<'static>; 3] {
    // SAFETY: nothing here closes them, so they're open for as long as this process runs.
    [0, 1, 2].map(|fd| unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) })
}

/// The most vCPUs the hypervisor gives a VM; None if it won't say.
pub fn max_vcpus() -> Option<u8> {
    hypervisor_max_vcpus()
        .and_then(|n| u8::try_from(n).ok())
        .filter(|&n| n > 0)
}

/// KVM's: KVM_CAP_MAX_VCPUS, else KVM_CAP_NR_VCPUS, else 4, as its API says.
#[cfg(target_os = "linux")]
fn hypervisor_max_vcpus() -> Option<u32> {
    use std::os::fd::AsRawFd;
    const KVM_CHECK_EXTENSION: libc::c_ulong = 0xAE03;
    const KVM_CAP_NR_VCPUS: libc::c_ulong = 9;
    const KVM_CAP_MAX_VCPUS: libc::c_ulong = 66;
    let kvm = std::fs::File::open("/dev/kvm").ok()?;
    // SAFETY: KVM_CHECK_EXTENSION reads its argument, a number, and returns one.
    let check =
        |cap: libc::c_ulong| unsafe { libc::ioctl(kvm.as_raw_fd(), KVM_CHECK_EXTENSION as _, cap) };
    match check(KVM_CAP_MAX_VCPUS) {
        n if n > 0 => Some(n as u32),
        _ => match check(KVM_CAP_NR_VCPUS) {
            n if n > 0 => Some(n as u32),
            _ => Some(4),
        },
    }
}

/// Hypervisor.framework's, which libkrun links.
#[cfg(target_os = "macos")]
fn hypervisor_max_vcpus() -> Option<u32> {
    unsafe extern "C" {
        fn hv_vm_get_max_vcpu_count(max_vcpu_count: *mut u32) -> i32;
    }
    let mut count = 0u32;
    // SAFETY: it writes one u32, where it's given.
    (unsafe { hv_vm_get_max_vcpu_count(&mut count) } == 0).then_some(count)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn hypervisor_max_vcpus() -> Option<u32> {
    None
}
