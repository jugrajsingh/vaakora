pub const MIN_AVAILABLE_BYTES: u64 = 1024 * 1024 * 1024;
pub const LANE_RESERVE_BYTES: u64 = 1536 * 1024 * 1024;

/// Memory the system can hand to a new process without swapping, in bytes: `MemAvailable` on
/// Linux; free, inactive and purgeable pages on macOS. Systems with neither report `u64::MAX`,
/// so the low-memory guard never refuses there.
#[cfg(target_os = "linux")]
pub fn available_bytes() -> std::io::Result<u64> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo")?).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "MemAvailable missing or malformed in /proc/meminfo",
        )
    })
}
#[cfg(target_os = "macos")]
pub fn available_bytes() -> std::io::Result<u64> {
    // SAFETY: every field of `vm_statistics64` is an integer, so all-zero bytes are a value.
    let mut info: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `info` is `count` integers long, which is what the kernel may write, and both
    // pointers live for the call.
    #[allow(
        deprecated,
        reason = "libc points `mach_host_self` at the mach2 crate; one call does not earn a new dependency"
    )]
    let status = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&raw mut info).cast::<libc::integer_t>(),
            &mut count,
        )
    };
    if status != libc::KERN_SUCCESS {
        return Err(std::io::Error::other(format!(
            "host_statistics64 failed with {status}"
        )));
    }
    // SAFETY: `sysconf` takes no pointers.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages_to_bytes(
        info.free_count,
        info.inactive_count,
        info.purgeable_count,
        page_size,
    )
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn available_bytes() -> std::io::Result<u64> {
    Ok(u64::MAX)
}

/// `MemAvailable` from `/proc/meminfo` text, in bytes. A missing line, a missing or non-numeric
/// value and an overflow are all `None`: unknown is never read as plenty.
pub fn parse_meminfo(meminfo: &str) -> Option<u64> {
    meminfo
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

/// Free, inactive and purgeable pages in bytes. Purgeable pages count because macOS hands them
/// back on demand; without them a healthy but busy Mac reads as short of memory. `page_size` is
/// `sysconf`'s answer, -1 when it failed.
#[cfg(any(target_os = "macos", test))]
fn pages_to_bytes(
    free: u32,
    inactive: u32,
    purgeable: u32,
    page_size: i64,
) -> std::io::Result<u64> {
    u64::try_from(page_size)
        .ok()
        .filter(|size| *size > 0)
        .and_then(|size| {
            (u64::from(free) + u64::from(inactive) + u64::from(purgeable)).checked_mul(size)
        })
        .ok_or_else(|| std::io::Error::other(format!("unusable page size {page_size}")))
}

/// Sizes synthesis concurrency from the measured resident memory and free-memory reserve.
pub fn lanes_for(mem_available: u64, base_rss: u64, lane_rss: u64, best_lanes: usize) -> usize {
    if lane_rss == 0 {
        return 1;
    }
    let ram_lanes = mem_available
        .saturating_sub(LANE_RESERVE_BYTES)
        .saturating_sub(base_rss)
        / lane_rss;
    ram_lanes.min(best_lanes.clamp(1, 3) as u64).clamp(1, 3) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_for_respects_reserve_best_and_floor() {
        let mib = 1024 * 1024;
        for (mem, base, lane, best, expected) in [
            (1434, 200, 100, 3, 1),
            (1536, 0, 100, 3, 1),
            (1836, 100, 100, 3, 2),
            (1936, 100, 100, 3, 3),
            (1935, 100, 100, 3, 2),
            (4096, 100, 100, 2, 2),
            (4096, 100, 100, 8, 3),
            (4096, 100, 100, 0, 1),
            (0, 200, 100, 3, 1),
            (4096, 100, 0, 3, 1),
        ] {
            assert_eq!(
                lanes_for(mem * mib, base * mib, lane * mib, best),
                expected,
                "mem={mem}, base={base}, lane={lane}, best={best}"
            );
        }
        assert_eq!(LANE_RESERVE_BYTES, 1536 * mib);
        assert_eq!(lanes_for(u64::MAX, 0, 1, 3), 3);
    }

    /// Guards the Linux parser: kB become bytes, and missing data is never read as safe.
    #[test]
    fn parses_available_memory_without_defaulting_missing_data_to_safe() {
        assert_eq!(
            parse_meminfo("MemTotal: 20 kB\nMemAvailable: 1048576 kB\n").unwrap(),
            1073741824
        );
        assert!(parse_meminfo("MemFree: 1048576 kB\n").is_none());
        assert!(parse_meminfo("MemAvailable: bad kB\n").is_none());
        assert!(parse_meminfo("MemAvailable:\n").is_none());
        assert!(parse_meminfo("MemAvailable: 18014398509481984 kB\n").is_none());
    }

    /// Guards the macOS arithmetic: all three page counts count, and a failed `sysconf` is an
    /// error.
    #[test]
    fn free_inactive_and_purgeable_pages_become_bytes() {
        assert_eq!(pages_to_bytes(3, 5, 7, 16384).unwrap(), 245760);
        assert_eq!(
            pages_to_bytes(u32::MAX, u32::MAX, u32::MAX, 16384).unwrap(),
            3 * u64::from(u32::MAX) * 16384
        );
        assert!(pages_to_bytes(3, 5, 7, -1).is_err());
        assert!(pages_to_bytes(3, 5, 7, 0).is_err());
    }

    /// Guards the Linux read end to end: this machine has a readable, non-zero `MemAvailable`.
    #[cfg(target_os = "linux")]
    #[test]
    fn available_reads_this_machine() {
        assert!(available_bytes().unwrap() > 0);
    }

    /// Guards the macOS read: more than nothing and no more than the installed memory.
    #[cfg(target_os = "macos")]
    #[test]
    fn available_is_plausible() {
        let mut installed: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        // SAFETY: `hw.memsize` is a 64-bit integer, `installed` is one and `len` says so; the
        // name is NUL-terminated and nothing is written to the kernel.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&raw mut installed).cast::<libc::c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(status, 0, "sysctlbyname hw.memsize");
        let available = available_bytes().unwrap();
        assert!(
            available > 0 && available <= installed,
            "available={available}, installed={installed}"
        );
    }
}
