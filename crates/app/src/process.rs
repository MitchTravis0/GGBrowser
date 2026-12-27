//! What the operating system knows about this process.

use std::time::Duration;

/// Time since the process was started, which is earlier than the start of `main`.
#[cfg(windows)]
pub fn age() -> Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 5];
    let [created, exited, kernel, user, now] = &mut times;
    // SAFETY: all pointers are to live locals, and the handle stands for this process.
    unsafe {
        GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user);
        GetSystemTimePreciseAsFileTime(now);
    }
    let ticks = |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Duration::from_nanos(ticks(&times[4]).saturating_sub(ticks(&times[0])) * 100)
}

/// Memory that only this process uses, in bytes.
#[cfg(windows)]
pub fn memory() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&counters) as u32;
    // SAFETY: the longer struct is allowed here, and its size is passed.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), size) };
    counters.PrivateUsage as u64
}

#[cfg(not(windows))]
pub fn age() -> Duration {
    // Good enough until measuring on Linux matters: starts at the first call.
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

#[cfg(not(windows))]
pub fn memory() -> u64 {
    0
}

/// Memory that no program uses now, in bytes.
#[cfg(windows)]
pub fn free_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the pointer is to a live local, which says how long it is.
    let done = unsafe { GlobalMemoryStatusEx(&mut status) };
    // What is promised to programs is limited, too.
    (done != 0).then_some(status.ullAvailPhys.min(status.ullAvailPageFile))
}

#[cfg(not(windows))]
pub fn free_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find_map(|line| line.strip_prefix("MemAvailable:"))?;
    Some(line.trim().strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
}

/// Moves a time in seconds since 1970 to the clock on the wall here, with summer time as it was then.
#[cfg(windows)]
pub fn local_time(seconds: i64) -> i64 {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
    };
    const FROM_1601: i64 = 11_644_473_600;
    let Some(ticks) = seconds.checked_add(FROM_1601).and_then(|seconds| seconds.checked_mul(10_000_000)) else {
        return seconds;
    };
    let mut time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: all pointers are to live locals, and null means the zone that this PC is set to.
    let done = unsafe {
        FileTimeToSystemTime(&time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTimeEx(null(), &utc, &mut local) != 0
            && SystemTimeToFileTime(&local, &mut time) != 0
    };
    if !done {
        // A date that Windows can't show.
        return seconds;
    }
    (i64::from(time.dwHighDateTime) << 32 | i64::from(time.dwLowDateTime)) / 10_000_000 - FROM_1601
}

/// In UTC for now, because the standard library doesn't know the time zone.
#[cfg(not(windows))]
pub fn local_time(seconds: i64) -> i64 {
    seconds
}

/// Without this, Windows can open a dialog of its own when a drive has no disk in it.
pub fn no_disk_dialogs() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
        // SAFETY: only sets a flag of this process.
        unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    }
}
