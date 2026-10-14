//! Necessary Windows clock FFI under ADR 0021.
//!
//! std exposes Instant/SystemTime but not QPC frequency or the paired native
//! observation; rustix does not provide Windows clocks, and the existing
//! winapi-util dependency has no clock wrapper. windows-sys supplies checked
//! ABI declarations. Only this module permits unsafe calls.
//!
//! QPF is fixed at system boot; caching that immutable hardware fact creates
//! no clock or correction owner. QPC remains uncorrected, as in OTP
//! sys/win32/sys_time.c. The existing VmClock drift window performs correction.
//! OTP's ten discarded counter bits qualify cross-processor quantization.
//! The wall sample uses OTP's GetSystemTime and SystemTimeToFileTime path.
//! Its 100 Hz resolution qualification follows sys_init_time; FILETIME's
//! 100 ns representation is not treated as host sampling resolution.
#![allow(unsafe_code)]

use super::{ClockError, HostSample, SECOND};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::SystemInformation::GetSystemTime;
use windows_sys::Win32::System::Time::SystemTimeToFileTime;

const MASK: i64 = 1023;
const FILETIME_UNIX_SECONDS: i128 = 11_644_473_600;

fn frequency() -> Result<i64, ClockError> {
    static FREQUENCY: std::sync::OnceLock<Result<i64, ClockError>> = std::sync::OnceLock::new();
    *FREQUENCY.get_or_init(|| {
        let mut frequency = 0_i64;
        // SAFETY: initialized, aligned i64 storage matches LARGE_INTEGER's
        // representation. Windows writes one value and retains no pointer.
        let success = unsafe { QueryPerformanceFrequency(&mut frequency) };
        if success == 0 {
            return Err(ClockError::HostRead);
        }
        if frequency <= 0 {
            return Err(ClockError::InvalidResolution);
        }
        Ok(frequency)
    })
}

pub(super) fn monotonic() -> Result<i64, ClockError> {
    let frequency = frequency()?;
    let ticks = loop {
        let mut counter = 0_i64;
        // SAFETY: the initialized, aligned output lives throughout the call;
        // QPC writes one LARGE_INTEGER and retains no pointer.
        if unsafe { QueryPerformanceCounter(&mut counter) } == 0 {
            return Err(ClockError::HostRead);
        }
        if counter < 0 {
            return Err(ClockError::Range);
        }
        // Match OTP's boundary avoidance before dropping the low ten bits.
        if counter & MASK != 0 {
            break counter & !MASK;
        }
        std::hint::spin_loop();
    };
    i64::try_from(i128::from(ticks) * i128::from(SECOND) / i128::from(frequency))
        .map_err(|_| ClockError::Range)
}

pub(super) fn system() -> Result<i64, ClockError> {
    let mut wall = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut calendar = SYSTEMTIME::default();
    // SAFETY: initialized SYSTEMTIME has the ABI layout supplied by windows-sys.
    // The synchronous API writes this one output and retains no pointer.
    unsafe { GetSystemTime(&mut calendar) };
    // SAFETY: both initialized ABI structs remain aligned and live throughout
    // the conversion. The input comes directly from GetSystemTime. Windows
    // retains neither pointer; failure is checked before using the output.
    if unsafe { SystemTimeToFileTime(&calendar, &mut wall) } == 0 {
        return Err(ClockError::HostRead);
    }
    let filetime = (u64::from(wall.dwHighDateTime) << 32) | u64::from(wall.dwLowDateTime);
    i64::try_from(i128::from(filetime) * 100 - FILETIME_UNIX_SECONDS * i128::from(SECOND))
        .map_err(|_| ClockError::Range)
}

pub(super) fn sample() -> Result<HostSample, ClockError> {
    super::paired_sources(monotonic, system)
}

pub(super) fn source_info(monotonic: bool) -> Result<super::HostTimeSource, ClockError> {
    let frequency = if monotonic {
        u64::try_from(frequency()?).map_err(|_| ClockError::Range)?
    } else {
        100
    };
    Ok(super::HostTimeSource {
        function: if monotonic {
            "QueryPerformanceCounter"
        } else {
            "GetSystemTime"
        },
        clock_id: None,
        resolution: if monotonic { frequency } else { 100 },
        used_resolution: monotonic.then_some(frequency >> 10),
        time_ns: if monotonic {
            self::monotonic()?
        } else {
            system()?
        },
    })
}

pub(super) fn resolution() -> Result<i64, ClockError> {
    let frequency = frequency()?;
    let counter_quantum =
        (i128::from(SECOND) * 1024 + i128::from(frequency) - 1) / i128::from(frequency);
    i64::try_from(counter_quantum.max(10_000_000)).map_err(|_| ClockError::Range)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_pair_uses_qualified_resolution_and_forward_counter() {
        assert!(resolution().expect("Windows reports its clock resolution") >= 10_000_000);
        let first = sample().expect("first Windows clock pair");
        let second = sample().expect("second Windows clock pair");
        assert!(second.monotonic >= first.monotonic);
        assert!(first.system > 0);
        assert!(second.system > 0);
    }
}
