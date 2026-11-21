//! Heap objects a collection keeps count at C BEAM's size.
//!
//! Some DREAM objects are smaller than OTP's: an external pid or port is two
//! words to OTP's four, an external reference two to four words to OTP's four
//! to six. A collection measures what it keeps, so a full sweep's survivors
//! (`recent_size`) and the data a minor collection promotes (`old_heap_size`)
//! count at OTP's size. The committed probe keeps 40 terms of each kind through
//! a full sweep and a minor collection and reports both, as the parent reads
//! them from the waiting worker's `garbage_collection_info`.
//!
//! The probe also reports the heap block sizes. Those are not compared: DREAM
//! sizes a block from its physical words (see the "Heap-block objects at OTP's
//! size" row of `otp-parity-gaps.md`).

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "gc_heap_object_sizes";

/// Kinds whose survivors still differ from C BEAM, with DREAM's
/// `(recent_size, old_heap_size)` and why.
const KNOWN_GAPS: [(&str, (u64, u64), &str); 2] = [
    (
        "flatmap",
        (400, 400),
        "a map built with literal keys gets its own keys tuple (OTP's \
         i_new_small_map_lit shares the literal one)",
    ),
    (
        "sub_bin",
        (600, 600),
        "an off-heap binary reached only through a sub-binary counts as a whole \
         off-heap binary (eight words) rather than OTP's three-word BinRef",
    ),
];

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .arg("-eval")
        .arg(format!("io:format(\"~w~n\", [{MODULE}:run()]), halt(0)."));
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg(format!("{MODULE}:run/0"))
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// Each kind with its ten numbers: after the full sweep and after the minor
/// collection, `heap_size`, `total_heap_size`, and the collection's
/// `heap_size`, `old_heap_size` and `recent_size`.
fn rows(output: &str) -> Vec<(String, Vec<u64>)> {
    let compact: String = output.chars().filter(|c| !c.is_whitespace()).collect();
    compact
        .trim_start_matches("[{")
        .trim_end_matches("}]")
        .split("}},{")
        .map(|row| {
            let (kind, rest) = row.split_once(',').expect("kind and sizes");
            let numbers = rest
                .split(|c: char| !c.is_ascii_digit())
                .filter(|n| !n.is_empty())
                .map(|n| n.parse().expect("size"))
                .collect::<Vec<u64>>();
            assert_eq!(numbers.len(), 10, "row {row}");
            (kind.to_owned(), numbers)
        })
        .collect()
}

/// The full sweep's `recent_size` and the minor collection's `old_heap_size`.
fn survivors(numbers: &[u64]) -> (u64, u64) {
    (numbers[4], numbers[8])
}

#[test]
fn collected_and_promoted_objects_count_at_otp_size() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path(MODULE);
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let oracle = support::run_bounded(otp_command(&otp, fixture_dir), WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM probe failed\nstdout:\n{}\nstderr:\n{}",
        oracle.stdout,
        oracle.stderr
    );
    let dream = support::run_bounded(dream_command(&otp, &fixture), WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe failed\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    let oracle_rows = rows(&oracle.stdout);
    let dream_rows = rows(&dream.stdout);
    assert_eq!(
        dream_rows.iter().map(|(kind, _)| kind).collect::<Vec<_>>(),
        oracle_rows.iter().map(|(kind, _)| kind).collect::<Vec<_>>()
    );
    for ((kind, dream), (_, oracle)) in dream_rows.iter().zip(&oracle_rows) {
        if let Some((_, pinned, reason)) = KNOWN_GAPS.iter().find(|(gap, ..)| gap == kind) {
            assert_ne!(survivors(oracle), *pinned, "{kind}: the pin must differ");
            assert_eq!(
                survivors(dream),
                *pinned,
                "{kind} moved; if {reason} is fixed, the pin retires"
            );
            continue;
        }
        assert_eq!(
            survivors(dream),
            survivors(oracle),
            "{kind}: recent_size after a full sweep and old_heap_size after the \
             minor collection that promotes it must match C BEAM"
        );
    }
}
