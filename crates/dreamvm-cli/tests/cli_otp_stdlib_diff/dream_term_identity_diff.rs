//! Pinned-OTP differential for term order, `=:=` and map keys on funs, maps and
//! references.
//!
//! Term order ties only on `=:=` terms in DREAM, so maps key on `=:=` on every
//! path. Pinned OTP agrees on ordinary terms; the `p_` rows must match it. Its
//! term order ignores a decoded fun's 16-byte `uniq` and arity, which its `=:=`
//! checks (`erts/emulator/beam/utils.c` orders funs by module, index and
//! `old_uniq`, while `erl_fun.c` keys fun entries on module, index, arity and
//! `uniq`), and its large-map and ETS hashes mix a remote reference's id count
//! (`erl_term_hashing.c`). DREAM also keeps `old_uniq` in a fun's identity,
//! where OTP's fun entry merges decoded funs that differ only there. The `d_`
//! rows pin both VMs' answers on those inputs, which
//! `docs/reference/otp-implementation-differences.md` records.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures")
}

fn run(mut command: Command) -> Output {
    let scratch = tempfile::tempdir().expect("create probe scratch directory");
    command
        .current_dir(scratch.path())
        .arg("-noshell")
        .arg("-pz")
        .arg(fixtures_dir())
        .arg("-eval")
        .arg("term_identity_probe:run(), halt().")
        .output()
        .expect("run term identity probe")
}

/// The `d_` rows: each VM's answer where pinned OTP's term order and `=:=` disagree.
const DIVERGENCES: &[(&str, &str, &str)] = &[
    // (row, pinned OTP, DREAM)
    ("d_decoded_funs_equal_arith", "{true,true}", "{false,false}"),
    ("d_decoded_funs_order", "{eq,eq,false}", "{lt,gt,true}"),
    ("d_decoded_funs_usort", "1", "3"),
    ("d_fun_keyed_maps", "{false,gt}", "{true,eq}"),
    (
        "d_distinct_funs_put_large",
        "{42,[missing,2,3]}",
        "{43,[1,2,3]}",
    ),
    ("d_padded_refs_from_list_large", "42", "41"),
    (
        "d_old_uniq_variants",
        "{true,true,eq,1}",
        "{false,false,lt,2}",
    ),
    ("d_ets_ordered_set_decoded_funs", "1", "2"),
    ("d_ets_bag_padded_refs", "1", "2"),
    ("d_ets_set_padded_refs", "none", "1"),
];

fn split(rows: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let mut parity = Vec::new();
    let mut divergence = Vec::new();
    for row in rows {
        match row.split_once('|') {
            Some((tag, value)) if tag.starts_with("d_") => {
                divergence.push((tag.to_owned(), value.to_owned()));
            }
            _ => parity.push(row.clone()),
        }
    }
    (parity, divergence)
}

#[test]
fn term_order_and_exact_equality_agree_and_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        panic!("the pinned OTP is required: run `mise install`");
    };
    let mut otp = Command::new(tool_bin(&otp_root, "erl"));
    otp.arg("-boot").arg("no_dot_erlang");
    let otp = run(otp);
    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run(dream);

    let (otp_parity, otp_divergence) = split(&result_lines(&String::from_utf8_lossy(&otp.stdout)));
    let (dream_parity, dream_divergence) =
        split(&result_lines(&String::from_utf8_lossy(&dream.stdout)));
    assert_eq!(
        otp_parity.len(),
        16,
        "pinned OTP ran the whole probe: {otp_parity:#?}\nstderr: {}",
        String::from_utf8_lossy(&otp.stderr)
    );
    assert_result_lines_match(
        &dream_parity,
        &otp_parity,
        &String::from_utf8_lossy(&dream.stderr),
        "term identity",
    );
    let pinned = |vm: usize| -> Vec<(String, String)> {
        DIVERGENCES
            .iter()
            .map(|row| {
                let value = if vm == 0 { row.1 } else { row.2 };
                (row.0.to_owned(), value.to_owned())
            })
            .collect()
    };
    assert_eq!(
        otp_divergence,
        pinned(0),
        "pinned OTP's answers on its inconsistent inputs"
    );
    assert_eq!(
        dream_divergence,
        pinned(1),
        "DREAM's =:=-consistent answers"
    );
    assert_eq!(dream.status.code(), Some(0), "DREAM halted normally");
}
