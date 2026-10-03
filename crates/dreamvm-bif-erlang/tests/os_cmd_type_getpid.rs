//! Behavioural tests for `os:type/0`, `os:getpid/0`, `os:version/0`,
//! and `os:perf_counter/0`.
//!
//! All tests run only on Unix (Linux / macOS), where `sh` is guaranteed.
//! Windows is excluded via `#[cfg(unix)]`.
//!
//! Behaviour is pinned against OTP 29.0.5 (the `mise.toml` oracle); the
//! `os:cmd/1` is covered by the real BEAM command differentials.
//!
//! OTP sources consulted:
//! - `lib/kernel/src/os.erl:383-384` -- `type/0`
//! - `lib/kernel/src/os.erl:153-155` -- `getpid/0`
//! - `lib/kernel/src/os.erl:401-402` -- `version/0` (delegates to `erlang:system_info(os_version)`)
//! - `erts/emulator/sys/unix/sys.c::os_version` -- three successive `get_number` calls
//! - `lib/kernel/src/os.erl` `perf_counter/0` stub and clock contract

use dreamvm_bif_erlang::BifTable;
use erly_etf::Term;
#[path = "support/selected_bif.rs"]
mod selected_bif;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn call_os(
    table: &BifTable,
    func: &str,
    args: &[Term],
) -> Result<Term, dreamvm_bif_traits::ExceptionSpec> {
    selected_bif::call(table, "os", func, args)
}

fn flatten_charlist(term: &Term) -> Option<String> {
    match term {
        Term::Nil => Some(String::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(|value| {
                let code = match value {
                    Term::SmallInteger(n) => u32::from(*n),
                    Term::Integer(n) => u32::try_from(*n).ok()?,
                    _ => return None,
                };
                char::from_u32(code)
            })
            .collect(),
        _ => None,
    }
}

fn integer(term: &Term) -> i64 {
    match term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        Term::BigInt(big) => {
            let magnitude = big
                .digits
                .iter()
                .rev()
                .fold(0_u64, |value, byte| (value << 8) | u64::from(*byte));
            let value = i64::try_from(magnitude).expect("host counter fits i64");
            if big.sign == erly_etf::Sign::Negative {
                -value
            } else {
                value
            }
        }
        other => panic!("expected integer, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// os:type/0
// ---------------------------------------------------------------------------

/// On Linux, `os:type/0` returns `{unix, linux}`.
#[cfg(target_os = "linux")]
#[test]
fn type_0_returns_unix_linux_on_linux() {
    let t = BifTable::new();
    let got = call_os(&t, "type", &[]).expect("type/0");
    match &got {
        Term::Tuple(elems) if elems.len() == 2 => {
            let family = match &elems[0] {
                Term::Atom(a) => a.as_str().to_owned(),
                other => panic!("expected atom for family, got {other:?}"),
            };
            let name = match &elems[1] {
                Term::Atom(a) => a.as_str().to_owned(),
                other => panic!("expected atom for name, got {other:?}"),
            };
            assert_eq!(family, "unix");
            assert_eq!(name, "linux");
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

/// On macOS, `os:type/0` returns `{unix, darwin}`.
#[cfg(target_os = "macos")]
#[test]
fn type_0_returns_unix_darwin_on_macos() {
    let t = BifTable::new();
    let got = call_os(&t, "type", &[]).expect("type/0");
    match &got {
        Term::Tuple(elems) if elems.len() == 2 => {
            let family = match &elems[0] {
                Term::Atom(a) => a.as_str().to_owned(),
                other => panic!("expected atom for family, got {other:?}"),
            };
            let name = match &elems[1] {
                Term::Atom(a) => a.as_str().to_owned(),
                other => panic!("expected atom for name, got {other:?}"),
            };
            assert_eq!(family, "unix");
            assert_eq!(name, "darwin");
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    }
}

/// On any unix, `os:type/0` returns `{unix, OsAtom}` where OsAtom is non-empty.
/// This complements the platform-specific tests above.
#[cfg(unix)]
#[test]
fn type_0_returns_unix_family_tuple_on_unix() {
    let t = BifTable::new();
    let got = call_os(&t, "type", &[]).expect("type/0");
    match &got {
        Term::Tuple(elems) if elems.len() == 2 => {
            let family = match &elems[0] {
                Term::Atom(a) => a.as_str().to_owned(),
                other => panic!("expected atom for family, got {other:?}"),
            };
            let name = match &elems[1] {
                Term::Atom(a) => a.as_str().to_owned(),
                other => panic!("expected atom for name, got {other:?}"),
            };
            // On all unix variants, family must be "unix".
            assert_eq!(family, "unix", "unix family must be `unix`");
            assert!(!name.is_empty(), "os name atom must be non-empty");
        }
        other => panic!("expected 2-tuple from os:type/0, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// os:getpid/0
// ---------------------------------------------------------------------------

/// `os:getpid/0` returns a non-empty charlist of decimal digits.
///
/// OTP spec: `Value :: string()` where the string is the decimal PID.
/// OTP source: `lib/kernel/src/os.erl:153-155`.
#[test]
fn getpid_0_returns_decimal_charlist() {
    let t = BifTable::new();
    let got = call_os(&t, "getpid", &[]).expect("getpid/0");
    let s = flatten_charlist(&got).expect("getpid must return a charlist");
    assert!(!s.is_empty(), "PID charlist must be non-empty");
    assert!(
        s.chars().all(|c| c.is_ascii_digit()),
        "PID charlist must contain only decimal digits, got {s:?}"
    );
}

/// The PID in the charlist matches the actual OS process ID as observed
/// by `std::process::id()`.
#[test]
fn getpid_0_matches_std_process_id() {
    let t = BifTable::new();
    let got = call_os(&t, "getpid", &[]).expect("getpid/0");
    let s = flatten_charlist(&got).expect("charlist");
    let pid_from_bif: u32 = s.parse().expect("PID must be a valid u32");
    assert_eq!(
        pid_from_bif,
        std::process::id(),
        "os:getpid/0 must return the current process PID"
    );
}

// ---------------------------------------------------------------------------
// os:version/0
//
// OTP 29.0.5: `os:version/0` is defined as `erlang:system_info(os_version)`,
// which on Linux returns `{Major, Minor, Release}` parsed from
// `utsname.release` by three successive `get_number` calls
// (`erts/emulator/sys/unix/sys.c::os_version`).  DREAM intercepts the call
// natively using the same parser via `crate::os_info::os_version_triple`.
//
// Shape contract verified against OTP 29.0.5:
//   os:version() -> {7,0,12}  (on this host: Linux 7.0.12-arch1-1)
// ---------------------------------------------------------------------------

/// `os:version/0` returns a 3-tuple matching OTP's `{Major, Minor, Release}`
/// shape.  All three components must be non-negative integers.
///
/// OTP source: `lib/kernel/src/os.erl:401-402` + `erts/emulator/sys/unix/sys.c`.
#[test]
fn version_0_is_a_non_negative_integer_triple() {
    let t = BifTable::new();
    let got = call_os(&t, "version", &[]).expect("os:version/0");
    match &got {
        Term::Tuple(elems) if elems.len() == 3 => {
            for (idx, elem) in elems.iter().enumerate() {
                let n = integer(elem);
                assert!(
                    n >= 0,
                    "os:version/0 component {idx} must be non-negative, got {n}"
                );
            }
        }
        other => panic!("os:version/0 must return a 3-tuple, got {other:?}"),
    }
}

/// On Linux, `os:version/0` parses the kernel release from
/// `/proc/sys/kernel/osrelease` using OTP's `get_number` algorithm:
/// split on `.`, take leading digits, stop at the first non-digit.
/// The triple must match what a direct parse of that file would produce.
///
/// Verified against OTP 29.0.5 on the same host:
///   /proc/sys/kernel/osrelease = "7.0.12-arch1-1"
///   os:version()               = {7, 0, 12}
#[cfg(target_os = "linux")]
#[test]
fn version_0_matches_proc_osrelease_parse_on_linux() {
    let t = BifTable::new();
    let got = call_os(&t, "version", &[]).expect("os:version/0");
    let (major, minor, patch) = match &got {
        Term::Tuple(elems) if elems.len() == 3 => {
            let m = integer(&elems[0]);
            let n = integer(&elems[1]);
            let p = integer(&elems[2]);
            (m, n, p)
        }
        other => panic!("expected 3-tuple, got {other:?}"),
    };

    // Parse the same file DREAM reads to derive the triple.
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();

    // OTP get_number: leading digits, split on '.', stop at non-digit.
    fn get_number(s: &str) -> (i64, &str) {
        if !s.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return (0, "");
        }
        let digits_end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let num: i64 = s[..digits_end].parse().unwrap_or(0);
        if let Some(dot) = s.find('.')
            && dot == digits_end
        {
            return (num, &s[dot + 1..]);
        }
        (num, "")
    }

    // Replicate the three get_number calls from sys.c::os_version.
    let (exp_major, r1) = get_number(&release);
    let (exp_minor, r2) = get_number(r1);
    let (exp_patch, _) = get_number(r2);

    assert_eq!(
        (major, minor, patch),
        (exp_major, exp_minor, exp_patch),
        "os:version/0 = {{{major},{minor},{patch}}} but /proc parse gives \
         {{{exp_major},{exp_minor},{exp_patch}}} from release = {release:?}"
    );
}

// ---------------------------------------------------------------------------
// os:perf_counter/0
//
// OTP 29.0.5: `os:perf_counter/0` returns a monotonically increasing integer
// counter in native units (nanoseconds, 1e9 Hz on 64-bit Linux).
// DREAM backs this with the monotonic clock (same source as
// `erlang:monotonic_time/0`).
//
// Shape verified against OTP 29.0.5:
//   os:perf_counter()              -> 417456410911100  (positive integer)
// ---------------------------------------------------------------------------

/// `os:perf_counter/0` returns a positive integer (native units, ns on 64-bit).
///
/// OTP source: `lib/kernel/src/os.erl:263-265` (NIF stub).
#[test]
fn perf_counter_0_is_a_positive_integer() {
    let t = BifTable::new();
    let got = call_os(&t, "perf_counter", &[]).expect("os:perf_counter/0");
    let n = integer(&got);
    assert!(n > 0, "os:perf_counter/0 must be positive, got {n}");
}

/// Two successive `os:perf_counter/0` calls return non-decreasing values
/// (monotonic clock guarantee).
///
/// OTP contract: the counter is monotonically increasing within a node.
#[test]
fn perf_counter_0_is_monotonically_non_decreasing() {
    let t = BifTable::new();
    let c1 = integer(&call_os(&t, "perf_counter", &[]).expect("first call"));
    let c2 = integer(&call_os(&t, "perf_counter", &[]).expect("second call"));
    assert!(
        c2 >= c1,
        "os:perf_counter/0 must be non-decreasing: first={c1}, second={c2}"
    );
}
