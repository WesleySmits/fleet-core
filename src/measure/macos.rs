//! The calls into macOS that no safe library covers.
#![allow(unsafe_code)]
// `libc` points to the crate `mach2` for some of these. Fleet uses only a few
// calls, which have not changed for many years, so it does without.
#![allow(deprecated)]

use std::ffi::CStr;
use std::ptr::null_mut;
use std::time::Duration;

use super::failed;
use crate::error::Error;
use crate::model::{Ticks, Usage};

unsafe extern "C" {
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;

    fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
}

pub fn cpu_ticks() -> Result<Ticks, Error> {
    let zero = libc::host_cpu_load_info { cpu_ticks: [0; 4] };
    // SAFETY: this is the struct that belongs to this flavor.
    let info = unsafe { statistics(libc::HOST_CPU_LOAD_INFO, zero)? };
    let ticks = |state: libc::c_int| info.cpu_ticks[state as usize];
    Ok(Ticks {
        busy: ticks(libc::CPU_STATE_USER)
            .wrapping_add(ticks(libc::CPU_STATE_NICE))
            .wrapping_add(ticks(libc::CPU_STATE_SYSTEM)),
        idle: ticks(libc::CPU_STATE_IDLE),
    })
}

pub fn memory() -> Result<Usage, Error> {
    // SAFETY: the struct has only integers, for which zero is a valid value.
    let zero: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    // SAFETY: this is the struct that belongs to this flavor.
    let pages = unsafe { statistics(libc::HOST_VM_INFO64, zero)? };
    // SAFETY: the system sets this value before `main` and never changes it.
    let page_size = unsafe { libc::vm_page_size } as u64;
    Usage::new(used_pages(&pages) * page_size, total_memory()?)
}

fn used_pages(pages: &libc::vm_statistics64) -> u64 {
    // The counters are not read at one moment, so they can differ a little.
    let apps = pages
        .internal_page_count
        .saturating_sub(pages.purgeable_count);
    u64::from(apps) + u64::from(pages.wire_count) + u64::from(pages.compressor_page_count)
}

/// One clock goes on during sleep and the other does not. Both begin when the computer starts,
/// and nobody can set them.
pub fn slept() -> Result<Duration, Error> {
    let read = |clock| {
        // SAFETY: it only takes a number and gives one, which is 0 if it fails.
        match unsafe { clock_gettime_nsec_np(clock) } {
            0 => Err(failed("macOS does not say how long this computer slept")),
            time => Ok(Duration::from_nanos(time)),
        }
    };
    super::difference(
        || read(libc::CLOCK_MONOTONIC_RAW),
        || read(libc::CLOCK_UPTIME_RAW),
    )
}

fn total_memory() -> Result<u64, Error> {
    sysctl_number(c"hw.memsize")
}

/// A value of the system in at most this many bytes, and how many it has.
fn sysctl<const MOST: usize>(name: &CStr) -> Result<([u8; MOST], usize), Error> {
    let mut value = [0; MOST];
    let mut size = MOST;
    // SAFETY: `name` ends in a zero byte. `value` and `size` live during the call,
    // and `size` is the size of `value`, so nothing is written past it.
    let status = unsafe {
        let value = value.as_mut_ptr().cast();
        libc::sysctlbyname(name.as_ptr(), value, &mut size, null_mut(), 0)
    };
    match status {
        0 => Ok((value, size)),
        _ => Err(unknown(name)),
    }
}

fn unknown(name: &CStr) -> Error {
    failed(format!(
        "macOS does not say what {} is",
        name.to_string_lossy()
    ))
}

pub fn sysctl_text(name: &CStr) -> Result<String, Error> {
    let (value, size) = sysctl::<256>(name)?;
    let text = CStr::from_bytes_until_nul(&value[..size]).ok();
    let text = text.and_then(|text| text.to_str().ok());
    text.filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| unknown(name))
}

/// Some numbers have four bytes and some eight.
pub fn sysctl_number(name: &CStr) -> Result<u64, Error> {
    let (value, size) = sysctl::<8>(name)?;
    let half = || u32::from_ne_bytes([value[0], value[1], value[2], value[3]]);
    match size {
        8 => Ok(u64::from_ne_bytes(value)),
        4 => Ok(half().into()),
        _ => Err(unknown(name)),
    }
}

/// A moment in milliseconds since 1970.
pub fn sysctl_time(name: &CStr) -> Result<u64, Error> {
    // Seconds in eight bytes, microseconds in four, and four that mean nothing.
    let (value, size) = sysctl::<16>(name)?;
    let seconds = value.first_chunk().map(|bytes| i64::from_ne_bytes(*bytes));
    let seconds = seconds.and_then(|seconds| u64::try_from(seconds).ok());
    match (seconds, size) {
        (Some(seconds), 16) => Ok(seconds * 1000),
        _ => Err(unknown(name)),
    }
}

/// Fills `info`. An older macOS may leave the last fields as they are.
///
/// # Safety
/// `T` must be the C struct that belongs to `flavor`.
unsafe fn statistics<T>(flavor: libc::host_flavor_t, mut info: T) -> Result<T, Error> {
    let mut count = (size_of::<T>() / size_of::<libc::integer_t>()) as u32;
    // SAFETY: `count` is the size of `info`, so the system writes nothing past
    // it. `mach_host_self` hands out a right to the port, which is given back
    // exactly once, after its last use.
    let status = unsafe {
        let host = libc::mach_host_self();
        let status = libc::host_statistics64(host, flavor, (&raw mut info).cast(), &mut count);
        mach_port_deallocate(libc::mach_task_self(), host);
        status
    };
    if status != libc::KERN_SUCCESS {
        return Err(failed(format!(
            "macOS refuses statistics {flavor}: error {status}"
        )));
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn used_memory_is_apps_and_wired_and_compressed() {
        // SAFETY: the struct has only integers, for which zero is a valid value.
        let mut pages: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        pages.internal_page_count = 1000;
        pages.purgeable_count = 100;
        pages.wire_count = 20;
        pages.compressor_page_count = 3;
        // Not in use: can be given away at once.
        pages.external_page_count = 5000;
        assert_eq!(used_pages(&pages), 923);
    }

    /// A wrong flavor, count or page size gives a very different number.
    #[test]
    fn the_numbers_are_possible() {
        assert!(cpu_ticks().unwrap().idle > 0);
        let memory = memory().unwrap();
        assert!(memory.used_bytes() > memory.total_bytes() / 20);
    }
}
