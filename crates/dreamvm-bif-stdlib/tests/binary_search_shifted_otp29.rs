//! `binary:matches/2` and `binary:split/2` search whole-byte subjects that are
//! shifted inside their parent, as the pinned OTP 29 accepts: a binary
//! extracted after a non-byte-aligned prefix keeps its window and its bytes.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
use dreamvm_core_bif::{BIF_RAW, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::binary::{
    alloc_binary_raw, read_binary, read_binary_bytes_any_offset, sub_bitstring_slice_raw,
};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test_toolchain::OtpInstallation;

fn run_erl(eval: &str) -> String {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .current_dir(repo_root)
        .args([
            "-noshell",
            "-eval",
            eval,
            "-s",
            "init",
            "stop",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("failed to invoke erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn bif_entry(name: &str, arity: u8) -> dreamvm_core_bif::CoreBifEntry {
    dreamvm_bif_stdlib::ORACLE_STDLIB_BIF_TABLE
        .iter()
        .copied()
        .find(|e| e.module == "binary" && e.name == name && e.arity == arity)
        .unwrap_or_else(|| panic!("binary:{name}/{arity} not registered"))
}

/// The words of a proper list, head first.
fn list_words(owner: &RegionOwner, list: RawWord) -> Vec<RawWord> {
    owner
        .with_turn_read(list, |read, bw| {
            let mut out = Vec::new();
            let mut cur = bw;
            while !cur.raw().is_nil() {
                let (h, t) = read.as_cons(cur).expect("proper list cons");
                out.push(h.raw());
                cur = t;
            }
            out
        })
        .unwrap()
}

#[test]
fn matches_and_split_search_a_shifted_whole_byte_binary() {
    // Lowercase-only payload, so the uppercase marker occurs exactly once.
    let mut payload: Vec<u8> = (0..143u8).map(|i| (i % 26) + 97).collect();
    let mark = b"MARKER";
    let mark_at = 120;
    payload[mark_at..mark_at + mark.len()].copy_from_slice(mark);
    let n = payload.len();
    let expected_matches = vec![(mark_at, mark.len())];
    // The shifted subject holds the first `n - 1` bytes of the payload, and
    // `binary:split/2` returns the bytes on either side of the first match.
    let view = &payload[..n - 1];
    let expected_parts = vec![
        view[..mark_at].to_vec(),
        view[mark_at + mark.len()..].to_vec(),
    ];

    // OTP oracle over the same payload and shape.
    let erl_out = run_erl(&format!(
        "T = <<{}>>, P = <<1:1, T/binary>>, \
         <<_:1, S:{}/binary, _Rest:8/bits>> = P, \
         io:format(\"~p|~p\", [binary:matches(S, <<\"MARKER\">>), lists:map(fun byte_size/1, binary:split(S, <<\"MARKER\">>))]), \
         halt().",
        payload
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(","),
        n - 1
    ));
    let (erl_matches, erl_split) = erl_out.split_once('|').unwrap();
    assert_eq!(erl_matches, "[{120,6}]");
    assert_eq!(
        erl_split,
        format!(
            "[{}]",
            expected_parts
                .iter()
                .map(|p| p.len().to_string())
                .collect::<Vec<_>>()
                .join(",")
        )
    );

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = EtsRegistry::new();
    let matches_bif = bif_entry("matches", 2);
    let split_bif = bif_entry("split", 2);
    let mut owner = RegionOwner::with_capacity(8192, 1024);
    let ((matches_res, split_res), _) = owner
        .with_bif_ctx(|ctx| {
            // The parent holds the payload shifted by one bit inside its bytes,
            // as `<<1:1, T/binary>>` lays it out; the window extracted at bit 1
            // carries `payload[..n - 1]` as whole bytes.
            let mut padded = vec![0u8; n];
            padded[0] = payload[0] >> 1;
            for k in 1..n {
                padded[k] = (payload[k - 1] << 7) | (payload[k] >> 1);
            }
            let parent = alloc_binary_raw(&mut ctx.heap, &padded);
            let shifted = sub_bitstring_slice_raw(&mut ctx.heap, parent, 1, (n - 1) * 8).unwrap();
            let pat = alloc_binary_raw(&mut ctx.heap, mark);
            let args = [
                BifVal::from_raw_unchecked_call(BIF_RAW, shifted),
                BifVal::from_raw_unchecked_call(BIF_RAW, pat),
            ];

            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
            let matches_res = (matches_bif.func)(&mut env, &args)
                .into_result()
                .unwrap_or_else(|err| panic!("binary:matches/2 failed: {err:?}"))
                .raw(dreamvm_core_bif::BIF_RAW);
            let split_res = (split_bif.func)(&mut env, &args)
                .into_result()
                .unwrap_or_else(|err| panic!("binary:split/2 failed: {err:?}"))
                .raw(dreamvm_core_bif::BIF_RAW);
            (matches_res, split_res)
        })
        .unwrap();

    // The matches are `{Pos, Len}` tuples in subject order.
    let got: Vec<(usize, usize)> = list_words(&owner, matches_res)
        .into_iter()
        .map(|item| {
            owner
                .with_turn_read(item, |read, bw| {
                    let pos = read.tuple_element_1based(bw, 1).unwrap();
                    let len = read.tuple_element_1based(bw, 2).unwrap();
                    (
                        pos.raw().as_small().unwrap() as usize,
                        len.raw().as_small().unwrap() as usize,
                    )
                })
                .unwrap()
        })
        .collect();
    assert_eq!(got, expected_matches);

    // Each split part carries the realigned bytes on either side of the mark.
    let items = list_words(&owner, split_res);
    let parts: Vec<Vec<u8>> = items
        .iter()
        .map(|&w| {
            owner
                .with_turn_read(w, |read, bw| {
                    // A part of a shifted subject may itself stay a shifted
                    // window of the parent, like OTP's split result.
                    read_binary(read, read.brand(bw.raw()))
                        .map(|view| view.as_slice().to_vec())
                        .or_else(|| read_binary_bytes_any_offset(read, read.brand(bw.raw())))
                        .unwrap()
                })
                .unwrap()
        })
        .collect();
    assert_eq!(parts, expected_parts);
}

#[test]
fn yielded_shifted_subject_search_reuses_the_realigned_bytes_across_slices() {
    // Above the inline threshold the search resumes across slices; a shifted
    // subject must be realigned once, not on every slice.
    let len = 2_000_000usize;
    // Lowercase-only content, so the uppercase marker occurs exactly once.
    let mut payload: Vec<u8> = (0..len).map(|i| (i % 26) as u8 + 97).collect();
    let mark = b"MARKER";
    let mark_at = len - 500;
    payload[mark_at..mark_at + mark.len()].copy_from_slice(mark);
    let mut padded = vec![0u8; len];
    padded[0] = payload[0] >> 1;
    for k in 1..len {
        padded[k] = (payload[k - 1] << 7) | (payload[k] >> 1);
    }
    let shifted_len = len - 1;
    let expected = vec![(mark_at, mark.len())];

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = EtsRegistry::new();
    let matches_bif = bif_entry("matches", 2);
    let mut owner = RegionOwner::with_capacity(1 << 20, 1 << 14);
    let ((matches_res, elapsed), _) = owner
        .with_bif_ctx(|ctx| {
            let padded_bin = alloc_binary_raw(&mut ctx.heap, &padded);
            let shifted =
                sub_bitstring_slice_raw(&mut ctx.heap, padded_bin, 1, (shifted_len) * 8).unwrap();
            let pat = alloc_binary_raw(&mut ctx.heap, mark);
            let args = [
                BifVal::from_raw_unchecked_call(BIF_RAW, shifted),
                BifVal::from_raw_unchecked_call(BIF_RAW, pat),
            ];
            let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
            let ret = (matches_bif.func)(&mut env, &args);
            assert!(ret.is_cold_outcome(), "the search must yield above 64 KiB");
            let outcome = take_pending_cold_outcome().expect("yielding search outcome");
            let BifColdOutcome::Yield {
                mut work,
                mut roots,
            } = *outcome
            else {
                panic!("expected a yielding search continuation");
            };
            let mut resources = ColdResourceTable::new();
            let started = Instant::now();
            let result = loop {
                // A small budget forces many resumed slices.
                match work.step(ctx, &atoms, &mut resources, &mut roots, 8) {
                    CoreYieldStep::Complete { result, .. } => break result,
                    CoreYieldStep::BudgetExhausted { .. } | CoreYieldStep::Yielded { .. } => {}
                    CoreYieldStep::Failed { .. } => panic!("yielding search failed"),
                    CoreYieldStep::Exception { .. }
                    | CoreYieldStep::GiveUp { .. }
                    | CoreYieldStep::Decline { .. } => {
                        panic!("yielding search aborted")
                    }
                }
            };
            (result, started.elapsed())
        })
        .unwrap();

    let got: Vec<(usize, usize)> = list_words(&owner, matches_res)
        .into_iter()
        .map(|item| {
            owner
                .with_turn_read(item, |read, bw| {
                    let pos = read.tuple_element_1based(bw, 1).unwrap();
                    let mark_len = read.tuple_element_1based(bw, 2).unwrap();
                    (
                        pos.raw().as_small().unwrap() as usize,
                        mark_len.raw().as_small().unwrap() as usize,
                    )
                })
                .unwrap()
        })
        .collect();
    assert_eq!(got, expected);
    // One realignment, not one per slice: re-realigning a 2,000,000-byte
    // subject on every slice costs seconds against milliseconds.
    assert!(
        elapsed < Duration::from_secs(2),
        "yielded shifted search took too long: {elapsed:?}"
    );
}
