//! Time that goes on while the watch sleeps.

use std::time::Duration;

pub fn now() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the pointer is to a timespec of this frame.
    let failed = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) } != 0;
    assert!(!failed, "no CLOCK_BOOTTIME");
    #[allow(clippy::unnecessary_cast)] // 32 bits on the watch
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}
