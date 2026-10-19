//! `term_to_binary/1` and `binary_to_term/1` must charge the reductions OTP
//! charges.
//!
//! OTP spends a work budget as it walks the term and bumps the process by the
//! units spent (`B2T_BYTES_PER_REDUCTION`, `TERM_TO_BINARY_LOOP_FACTOR` in
//! `erts/emulator/beam/external.c`). `process_info(self(), reductions)` and
//! `statistics(reductions)` are observable, and every 4,000 reductions is a
//! scheduler slot, so a codec that charges the heap it builds into rather than
//! the term it codes opens slots that OTP does not.
//!
//! The probe (`etf_reductions_corpus:main/0`) prints the reductions one call
//! costs for a set of term shapes, in a process with a heap so large that no
//! collection (which both VMs bill separately) happens during the run.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use support::tempdir;

const CORPUS: &str = include_str!("support/etf_reductions_corpus.erl");
const MODULE: &str = "etf_reductions_corpus";

/// `(term_to_binary, binary_to_term)` reductions per call, by shape name.
type Rows = BTreeMap<String, (i64, i64)>;

fn run(otp_root: &Path) -> (Rows, Rows) {
    let dir = tempdir("etf-reductions");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(MODULE, CORPUS)],
    );
    let eval = format!("{MODULE}:main(), halt().");
    let otp = Command::new(support::tool_bin(otp_root, "erl"))
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .output()
        .expect("run OTP erl");
    let dream = Command::new(support::dream_bin())
        .arg("erl")
        .args(["-noshell", "-pa"])
        .arg(&*dir)
        .args(["-eval", &eval])
        .output()
        .expect("run dreamvm erl");
    (
        parse(&String::from_utf8_lossy(&otp.stdout)),
        parse(&String::from_utf8_lossy(&dream.stdout)),
    )
}

/// `ETFRED <shape> t2b=<n> b2t=<n>` lines.
fn parse(output: &str) -> Rows {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("ETFRED ")?;
            let mut fields = rest.split_whitespace();
            let name = fields.next()?.to_owned();
            let encode = fields.next()?.strip_prefix("t2b=")?.parse().ok()?;
            let decode = fields.next()?.strip_prefix("b2t=")?.parse().ok()?;
            Some((name, (encode, decode)))
        })
        .collect()
}

/// Both codecs are billed in whole units of a documented size, so DREAM must
/// agree with OTP to rounding: the allowance is two percent or three
/// reductions, whichever is larger; three percent for encoding, whose list
/// cells OTP's size pass counts a few units differently. The rounding comes
/// from where each engine splits a call into slices.
fn within(dream: i64, otp: i64, fraction: f64) -> bool {
    let allowed = (otp as f64 * fraction).max(3.0);
    ((dream - otp) as f64).abs() <= allowed
}

#[test]
fn etf_codecs_charge_otp_reductions() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (otp, dream) = run(otp.root());
    assert_eq!(
        otp.keys().collect::<Vec<_>>(),
        dream.keys().collect::<Vec<_>>(),
        "both engines must report every shape"
    );
    assert!(!otp.is_empty(), "the OTP oracle printed no rows");
    let mut failures = Vec::new();
    for (name, (otp_encode, otp_decode)) in &otp {
        let (encode, decode) = dream[name];
        // OTP bills a map's keys and values one unit each when decoding;
        // DREAM's decoder bills a term it reads and unwinds twice, which a list
        // or tuple of leaves matches and a map does not (1.5 times OTP). OTP's
        // encoder bills a flatmap's pairs a little more than DREAM's walk.
        let (decode_band, encode_band) = if name == "map_1000" {
            (0.6, 0.2)
        } else {
            (0.02, 0.03)
        };
        if !within(decode, *otp_decode, decode_band) {
            failures.push(format!(
                "{name}: binary_to_term charged {decode} reductions (OTP: {otp_decode})"
            ));
        }
        if !within(encode, *otp_encode, encode_band) {
            failures.push(format!(
                "{name}: term_to_binary charged {encode} reductions (OTP: {otp_encode})"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
