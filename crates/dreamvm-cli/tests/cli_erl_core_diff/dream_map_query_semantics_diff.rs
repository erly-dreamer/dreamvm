//! Compound-key map queries and exact equality against the pinned OTP.
//!
//! One Erlang module (`support/map_query_corpus.erl`) is compiled once with the
//! pinned `erlc` and run on OTP and on DREAM. Every printed line must match
//! byte for byte. The corpus covers:
//!
//! - `maps:is_key/2` called directly (which erlc compiles to the guard BIF)
//!   and dynamically (`apply/3`, an external fun, `Mod:Fun`, and its
//!   `{badmap, M}` error), `erlang:is_map_key/2`, `maps:get/2,3`,
//!   `erlang:map_get/2`, `maps:find/2`, a `#{Key := _}` match, and
//!   `sets:is_element/2` on version-2 sets built two ways;
//! - keys `1`, `1.0`, `0`, `0.0`, `-0.0`, bignums and their float images,
//!   heap and reference-counted binaries, sub-binaries and bitstrings,
//!   strings, improper lists, nested tuples that mix integers and floats, flat
//!   and HAMT maps as keys, local and external pids, references, funs, ports;
//! - maps built by `from_list`, by successive puts, by `:=` updates, by
//!   `maps:remove`, received in a message, read from ETS and read from
//!   `persistent_term`, with 0, 1, 32, 33, 64 and 1000 entries, plus module
//!   literal flat and HAMT maps;
//! - a 10,000-element list key and a deeply shared `{X, X}` key, which exceed
//!   any small inline work bound;
//! - lookups interleaved with forced garbage collections on a small heap;
//! - `=:=`, `=/=` and `==` over every pair of those keys, directly and nested.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;
use support::tempdir;

const CORPUS: &str = include_str!("../support/map_query_corpus.erl");
const MODULE: &str = "map_query_corpus";

fn output_tail(output: &[u8]) -> String {
    String::from_utf8_lossy(&output[output.len().saturating_sub(4096)..]).into_owned()
}

/// Run `Module:Function()` on OTP and on DREAM and return both stdouts.
fn run_both(otp_root: &Path, function: &str) -> (String, String) {
    let dir = tempdir("map-query-corpus");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:{function}(), halt().");
    let mut otp_cmd = Command::new(support::tool_bin(otp_root, "erl"));
    otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]);
    let otp = support::output_bounded(&mut otp_cmd, Duration::from_secs(30));
    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval]);
    let dream = support::output_bounded(&mut dream_cmd, Duration::from_secs(90));
    let otp_stdout = String::from_utf8_lossy(&otp.stdout).into_owned();
    let dream_stdout = String::from_utf8_lossy(&dream.stdout).into_owned();
    assert!(
        otp.status.success() && dream.status.success(),
        "{MODULE}:{function} must complete on both engines\n\
         OTP status: {}\nstderr tail:\n{}\nstdout tail:\n{}\n\
         DREAM status: {}\nstderr tail:\n{}\nstdout tail:\n{}",
        otp.status,
        output_tail(&otp.stderr),
        output_tail(&otp.stdout),
        dream.status,
        output_tail(&dream.stderr),
        output_tail(&dream.stdout),
    );
    (otp_stdout, dream_stdout)
}

#[test]
fn compound_map_queries_and_equality_match_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run_both(otp.root(), "main");
    assert!(
        otp.lines().count() > 4000,
        "the OTP oracle printed an unexpectedly short corpus"
    );
    let mut divergences = Vec::new();
    for (index, (expected, actual)) in otp.lines().zip(dream.lines()).enumerate() {
        if expected != actual {
            divergences.push(format!(
                "line {}:\n  OTP:   {expected}\n  DREAM: {actual}",
                index + 1
            ));
        }
    }
    assert_eq!(
        otp.lines().count(),
        dream.lines().count(),
        "OTP and DREAM printed different numbers of lines\n\
         First differing rows (tail):\n{}\nOTP tail:\n{}\nDREAM tail:\n{}",
        output_tail(
            divergences
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
                .as_bytes(),
        ),
        output_tail(otp.as_bytes()),
        output_tail(dream.as_bytes()),
    );
    assert!(
        divergences.is_empty(),
        "{} divergence(s), first {}:\n{}",
        divergences.len(),
        divergences.len().min(10),
        divergences
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
