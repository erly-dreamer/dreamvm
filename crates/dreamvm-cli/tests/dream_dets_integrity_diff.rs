//! Differential sweep of dets PERSISTENCE / INTEGRITY vs the pinned OTP.
//!
//! Where `dream_dets_advanced_diff.rs` locks the in-process operation surface
//! (insert / lookup / select / info / folds), this lock targets the on-disk
//! contract: the bytes dets writes, the recovery path it walks when a file was
//! not closed cleanly, and the slot-traversal order. A divergence here routes
//! into DREAM's `prim_file` substrate plus the term / ETF / hashing machinery
//! that `dets_v9.erl` runs on -- never into `dets.beam`.
//!
//! ## Surface covered
//!
//! - **Byte-for-byte file format.** A fixed dataset (ints, atoms, nested
//!   tuples, binaries) written by `dreamvm escript` and by OTP `escript` produces
//!   an identical file on disk, and each VM reads the other's file back to the
//!   same `phash2` of the sorted contents. This is the load-bearing fact for
//!   mnesia disc_copies portability: a DREAM node and a C-BEAM node must share
//!   dets files transparently.
//! - **not-closed-properly recovery.** A table left unsynced by a hard
//!   `erlang:halt/0` is reopened: `{repair, false}` must reject it with
//!   `{error, {needs_repair, File}}`; the default repair must silently rebuild.
//! - **truncation repair-scan.** A cleanly-closed file truncated mid-body must
//!   drive the heavy repair scan (rehash + rebuild) and recover the *same*
//!   surviving object count and contents on both VMs.
//! - **slot traversal order.** `first/next` and a full `match_object('_')`
//!   scan over a 200-object bag walk the impl-defined slot order; because the
//!   on-disk layout is identical, that order must match C BEAM exactly
//!   (`phash2` of the walk).
//!
//! ## Findings
//!
//! Clean sweep. DREAM- and OTP-written files are byte-identical; each VM reads
//! the other's file with an identical content hash; the dirty-file reject /
//! silent-repair split, the truncation repair-scan recovery, and the slot-walk
//! order all match the pinned OTP.
//!
//! ## Why differential, not golden
//!
//! The drivers print deterministic `tag|term` lines (hashes, sizes, sorted
//! contents -- never a node-local ref/pid). OTP runs live as a sanity gate; a
//! baseline shift fails loudly rather than silently re-pinning.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Write `body` to an executable `.escript` in a test-owned workspace.
fn write_escript(work: &Path, label: &str, body: &str) -> PathBuf {
    let p = work.join(label).with_extension("escript");
    std::fs::write(&p, body).expect("write driver escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat driver").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod driver");
    }
    p
}

/// Run an escript under `bin` (prefixing the dream subcommand args) with `args`,
/// returning the `tag|term` result lines in driver order. Boot / compiler
/// chatter is filtered: a result line is `<tag>|<term>` with a lowercase /
/// digit / underscore tag. The driver runs in its own process group under a
/// wall-clock bound and must exit 0, as every driver here ends in `halt(0)`; a
/// timeout or any other status fails the test with the child's streams.
fn run(bin: &Path, prefix: &[&str], script: &Path, args: &[&str], otp_root: &Path) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .arg(script)
        .args(args)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = dreamvm_test::toolchain::run_bounded(cmd, support::scaled(Duration::from_secs(6)));
    assert!(
        !out.timed_out && out.status.success(),
        "dets integrity driver {} did not exit 0 (timed_out={}, status={:?}):\nstdout:\n{}\nstderr:\n{}",
        script.display(),
        out.timed_out,
        out.status,
        out.stdout,
        out.stderr
    );
    out.stdout
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// Writes a fixed dataset to the dets file given as arg 1.
const WRITER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([File]) ->
    _ = file:delete(File),
    {ok, w} = dets:open_file(w, [{file, File}, {type, set}, {keypos, 1}]),
    dets:insert(w, [{N, {payload, N, N*N, atom_for(N)}} || N <- lists:seq(1, 100)]),
    dets:insert(w, [{key_atom, "string value"}, {{nested, tuple}, [1,2,3]}]),
    dets:insert(w, {bin_key, <<"some binary data here that is longish">>}),
    ok = dets:close(w),
    io:format("wrote_ok|true~n"),
    halt(0).
atom_for(N) -> list_to_atom("a" ++ integer_to_list(N rem 7)).
"#;

/// Reads a dets file (written by either VM) and prints deterministic facts.
const READER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([File]) ->
    p("is_dets_file", fun() -> dets:is_dets_file(File) end),
    {ok, r} = dets:open_file(r, [{file, File}, {access, read}]),
    p("size", fun() -> dets:info(r, size) end),
    p("type", fun() -> dets:info(r, type) end),
    p("keypos", fun() -> dets:info(r, keypos) end),
    p("lookup_42", fun() -> dets:lookup(r, 42) end),
    p("lookup_nested", fun() -> dets:lookup(r, {nested, tuple}) end),
    p("lookup_bin", fun() -> dets:lookup(r, bin_key) end),
    p("checksum", fun() -> erlang:phash2(lists:sort(dets:match_object(r, '_'))) end),
    dets:close(r),
    halt(0).
p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Inserts 200 objects then HARD-halts without close/sync, leaving the file
/// marked not-properly-closed (the recovery trigger).
const CRASH_WRITER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([File]) ->
    _ = file:delete(File),
    {ok, d} = dets:open_file(d, [{file, File}, {type, set}, {auto_save, infinity}]),
    dets:insert(d, [{N, N*N} || N <- lists:seq(1, 200)]),
    erlang:halt(0).
"#;

/// Writes a cleanly-closed file with size-varied objects (arg 1).
const CLEAN_WRITER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([File]) ->
    _ = file:delete(File),
    {ok, c} = dets:open_file(c, [{file, File}, {type, set}]),
    dets:insert(c, [{N, {data, N, lists:duplicate(N rem 20, $x)}} || N <- lists:seq(1, 300)]),
    ok = dets:close(c),
    io:format("ok|true~n"), halt(0).
"#;

/// Reopens a (possibly dirty / truncated) file under the repair mode in arg 2
/// and reports the outcome deterministically.
const REOPEN: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([File, Mode]) ->
    Opts = case Mode of
        "default" -> [];
        "force"   -> [{repair, force}];
        "false"   -> [{repair, false}]
    end,
    p("open_result", fun() ->
        case dets:open_file(rr, [{file, File} | Opts]) of
            {ok, rr} ->
                Sz = dets:info(rr, size),
                L99 = dets:lookup(rr, 99),
                dets:close(rr),
                {ok, Sz, L99};
            {error, {needs_repair, _}} -> needs_repair;
            {error, Reason} -> {error, Reason}
        end
    end),
    halt(0).
p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Walks `first/next` slot order and a full scan over a 200-object bag, then
/// the raw `bchunk` payload, and prints a `phash2` of each (order-sensitive).
const ORDER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    BF = filename:join(Dir, "bag.dets"),
    _ = file:delete(BF),
    {ok, b} = dets:open_file(b, [{file, BF}, {type, bag}]),
    dets:insert(b, [{N rem 13, N} || N <- lists:seq(1, 200)]),
    Keys = walk(b, dets:first(b), []),
    p("bag_walk_order", erlang:phash2(Keys)),
    p("bag_walk_len", length(Keys)),
    All = dets:match_object(b, '_'),
    p("bag_scan_order", erlang:phash2(All)),
    p("bag_scan_len", length(All)),
    dets:close(b),
    CF = filename:join(Dir, "bc.dets"),
    _ = file:delete(CF),
    {ok, c} = dets:open_file(c, [{file, CF}, {type, set}]),
    dets:insert(c, [{N, N*N} || N <- lists:seq(1, 100)]),
    Chunks = collect(c, dets:bchunk(c, start), []),
    p("bchunk_payload_hash", erlang:phash2(Chunks)),
    dets:close(c),
    halt(0).
p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).
walk(_T, '$end_of_table', Acc) -> lists:reverse(Acc);
walk(T, K, Acc) -> walk(T, dets:next(T, K), [K | Acc]).
collect(_T, '$end_of_table', Acc) -> lists:reverse(Acc);
collect(T, {Cont, Data}, Acc) -> collect(T, dets:bchunk(T, Cont), [Data | Acc]).
"#;

/// A DREAM-written dets file and an OTP-written dets file (same dataset) are
/// byte-identical on disk, and each VM reads the other's file back to the same
/// sorted-content hash. This is the load-bearing portability fact for mnesia
/// disc_copies: a DREAM node and a C-BEAM node share dets files transparently.
#[test]
fn dream_dets_file_format_round_trips_with_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let work = support::tempdir("dets-format");
    let writer = write_escript(&work, "writer", WRITER);
    let reader = write_escript(&work, "reader", READER);

    let dream_file = work.join("dream-written.dets");
    let otp_file = work.join("otp-written.dets");
    let df = dream_file.to_string_lossy().into_owned();
    let of = otp_file.to_string_lossy().into_owned();

    // Each VM writes the fixed dataset.
    let dw = run(
        &support::dream_bin(),
        &["escript"],
        &writer,
        &[&df],
        &otp_root,
    );
    let ow = run(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &writer,
        &[&of],
        &otp_root,
    );
    assert_eq!(dw, vec!["wrote_ok|true"], "DREAM writer failed: {dw:?}");
    assert_eq!(ow, vec!["wrote_ok|true"], "OTP writer failed: {ow:?}");

    // The on-disk bytes are identical.
    let dream_bytes = std::fs::read(&dream_file).expect("read dream-written dets");
    let otp_bytes = std::fs::read(&otp_file).expect("read otp-written dets");
    assert_eq!(
        dream_bytes,
        otp_bytes,
        "DREAM-written dets file differs byte-for-byte from the pinned OTP's for the \
         same dataset (size dream={} otp={}); mnesia disc_copies portability depends \
         on this format identity",
        dream_bytes.len(),
        otp_bytes.len()
    );

    // OTP reads the DREAM file; DREAM reads the OTP file; both reproduce the
    // same deterministic facts (content hash included).
    let otp_reads_dream = run(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &reader,
        &[&df],
        &otp_root,
    );
    let dream_reads_otp = run(
        &support::dream_bin(),
        &["escript"],
        &reader,
        &[&of],
        &otp_root,
    );

    assert!(
        otp_reads_dream.len() >= 8,
        "sanity: OTP reading the DREAM file emitted too few lines: {otp_reads_dream:?}"
    );
    assert_eq!(
        dream_reads_otp, otp_reads_dream,
        "cross-VM dets read diverged: DREAM reading the OTP file did not reproduce \
         OTP reading the DREAM file (content hash / lookups must match)"
    );
}

/// A file left not-closed-properly by a hard halt is rejected under
/// `{repair, false}` (`needs_repair`) and silently rebuilt under the default,
/// identically on DREAM and OTP, for files written by either VM.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_dets_dirty_recovery_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let work = support::tempdir("dets-dirty-recovery");
    let crash = write_escript(&work, "crash", CRASH_WRITER);
    let reopen = write_escript(&work, "reopen", REOPEN);

    // For each producer VM, write a dirty file, then have BOTH VMs reopen a
    // private copy (open repairs in place) under default + false.
    for (producer_bin, producer_prefix, producer_tag) in [
        (support::dream_bin(), &["escript"][..], "dream"),
        (support::tool_bin(&otp_root, "escript"), &[][..], "otp"),
    ] {
        let dirty = work.join(format!("dirty-{producer_tag}.dets"));
        let dpath = dirty.to_string_lossy().into_owned();
        let _ = run(&producer_bin, producer_prefix, &crash, &[&dpath], &otp_root);
        assert!(
            std::fs::metadata(&dirty).is_ok(),
            "{producer_tag} crash-writer left no file"
        );

        for mode in ["default", "false"] {
            // Each reopener gets a fresh copy of the same dirty bytes.
            let otp_copy = work.join(format!("dirty-{producer_tag}-{mode}-otp.dets"));
            let dream_copy = work.join(format!("dirty-{producer_tag}-{mode}-dream.dets"));
            std::fs::copy(&dirty, &otp_copy).expect("copy dirty for otp");
            std::fs::copy(&dirty, &dream_copy).expect("copy dirty for dream");
            let op = otp_copy.to_string_lossy().into_owned();
            let dp = dream_copy.to_string_lossy().into_owned();

            let otp_out = run(
                &support::tool_bin(&otp_root, "escript"),
                &[],
                &reopen,
                &[&op, mode],
                &otp_root,
            );
            let dream_out = run(
                &support::dream_bin(),
                &["escript"],
                &reopen,
                &[&dp, mode],
                &otp_root,
            );

            // The oracle must show the documented outcome: the default mode
            // repairs the unsynced file (its lost inserts leave it empty) and
            // `{repair, false}` rejects it. Equality alone would also accept
            // two matching failures.
            let expected = match mode {
                "default" => vec!["open_result|{ok,0,[]}".to_owned()],
                _ => vec!["open_result|needs_repair".to_owned()],
            };
            assert_eq!(
                otp_out, expected,
                "OTP oracle (producer={producer_tag} repair={mode})"
            );
            assert_eq!(
                dream_out, otp_out,
                "dirty-file reopen diverged (producer={producer_tag} repair={mode}): \
                 DREAM={dream_out:?} OTP={otp_out:?}"
            );
        }
    }
}

/// A cleanly-closed file truncated mid-body drives the heavy repair scan
/// (rehash + rebuild). DREAM recovers the same surviving object count and the
/// same surviving record for a probed key as OTP, under default + force repair.
#[test]
fn dream_dets_truncation_repair_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let work = support::tempdir("dets-truncation-repair");
    let clean = write_escript(&work, "clean", CLEAN_WRITER);
    let reopen = write_escript(&work, "reopen-trunc", REOPEN);

    // Build the clean file once (with OTP, the reference) and truncate to 70%.
    let base = work.join("clean-base.dets");
    let bp = base.to_string_lossy().into_owned();
    let cw = run(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &clean,
        &[&bp],
        &otp_root,
    );
    assert_eq!(cw, vec!["ok|true"], "clean writer failed: {cw:?}");
    let full = std::fs::metadata(&base).expect("stat clean base").len();
    let trunc = full * 70 / 100;

    for mode in ["default", "force"] {
        let otp_copy = work.join(format!("trunc-{mode}-otp.dets"));
        let dream_copy = work.join(format!("trunc-{mode}-dream.dets"));
        std::fs::copy(&base, &otp_copy).expect("copy for otp");
        std::fs::copy(&base, &dream_copy).expect("copy for dream");
        // Truncate both copies to the same length.
        for c in [&otp_copy, &dream_copy] {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(c)
                .expect("open for truncate");
            f.set_len(trunc).expect("truncate");
        }
        let op = otp_copy.to_string_lossy().into_owned();
        let dp = dream_copy.to_string_lossy().into_owned();

        let otp_out = run(
            &support::tool_bin(&otp_root, "escript"),
            &[],
            &reopen,
            &[&op, mode],
            &otp_root,
        );
        let dream_out = run(
            &support::dream_bin(),
            &["escript"],
            &reopen,
            &[&dp, mode],
            &otp_root,
        );

        // The oracle must reopen successfully and keep some, but not all, of
        // the 300 objects, including the probed record. Equality alone would
        // also accept two matching failures.
        assert_eq!(otp_out.len(), 1, "OTP oracle (repair={mode}): {otp_out:?}");
        let survivors = otp_out[0]
            .strip_prefix("open_result|{ok,")
            .and_then(|rest| rest.split_once(','))
            .and_then(|(n, _)| n.parse::<u32>().ok())
            .unwrap_or_else(|| panic!("OTP oracle did not reopen (repair={mode}): {otp_out:?}"));
        assert!(
            (1..300).contains(&survivors) && otp_out[0].contains("[{99,{data,99,"),
            "OTP oracle (repair={mode}) must keep a strict subset including key 99: {otp_out:?}"
        );
        assert_eq!(
            dream_out, otp_out,
            "truncation repair-scan diverged (repair={mode}): DREAM={dream_out:?} OTP={otp_out:?}"
        );
    }
}

/// `first/next` slot-walk order, full-scan `match_object('_')` order, and the
/// raw `bchunk` payload over a bag are impl-defined but deterministic; because
/// the on-disk layout is identical, the order (hashed) must match OTP exactly.
#[test]
fn dream_dets_traversal_order_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP");
        return;
    };
    let work = support::tempdir("dets-traversal-order");
    let order = write_escript(&work, "order", ORDER);

    let otp_dir = work.join("order-otp");
    let dream_dir = work.join("order-dream");
    std::fs::create_dir_all(&otp_dir).expect("mk otp dir");
    std::fs::create_dir_all(&dream_dir).expect("mk dream dir");
    let od = otp_dir.to_string_lossy().into_owned();
    let dd = dream_dir.to_string_lossy().into_owned();

    let otp_out = run(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &order,
        &[&od],
        &otp_root,
    );
    let dream_out = run(
        &support::dream_bin(),
        &["escript"],
        &order,
        &[&dd],
        &otp_root,
    );

    assert!(
        otp_out.len() >= 5,
        "sanity: OTP order driver emitted too few lines: {otp_out:?}"
    );
    assert_eq!(
        dream_out, otp_out,
        "dets traversal order diverged from the pinned OTP: DREAM={dream_out:?} OTP={otp_out:?}"
    );
}
