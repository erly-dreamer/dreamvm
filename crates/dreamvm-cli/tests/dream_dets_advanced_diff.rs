//! Differential sweep of dets ADVANCED operations vs the pinned OTP.
//!
//! dets runs as real OTP stdlib bytecode (`dets.erl`, `dets_v9.erl`,
//! `dets_utils.erl`) on DREAM, layered over DREAM's `prim_file` substrate plus
//! the term / ETF / select / match-spec machinery. There are no Rust dets BIFs;
//! any divergence in the advanced surface therefore routes into the DREAM
//! file-I/O / BIF / interp / ETS layer -- never into `dets.beam`. This test
//! drives the whole stack end-to-end through `dreamvm escript` (the real bytecode
//! path: `dets:open_file/2` -> `dets_server` under `kernel_safe_sup` -> file
//! ops) and asserts DREAM's printed result for each probe is byte-identical to
//! The pinned OTP's `escript` on the same driver.
//!
//! A prior lane confirmed the *basic* path (open/insert/lookup/close) and
//! byte-level on-disk format identity; this sweep targets the advanced surface
//! the basic probe does not reach.
//!
//! ## Surface covered
//!
//! Types: `set` / `bag` / `duplicate_bag` object semantics (dup-key overwrite,
//! dup-object collapse, dup-object retention). `insert_new/2` (single + list,
//! all-or-nothing on conflict). `update_counter/3` (increment, `{Pos,Incr}`
//! tuple form, missing-key badarg). `select/2` with map-pattern heads + guards
//! (the recently-landed ETS match-spec map-pattern fix carries to dets),
//! `select_delete/2` (incl. map-pattern head). `match/3` + `select/3`
//! continuation drain to exhaustion. `info/2` key shapes (type, keypos, size,
//! no_keys, no_objects, no_slots triple, filename, file_size, safe_fixed,
//! memory, access, auto_save). `keypos /= 1`. `foldl` / `foldr`. `to_ets/2` /
//! `from_ets/2`. `traverse/2` early-break. `open_file/1` reopen. The
//! reopen-after-close persistence round-trip. Error shapes (bad type, bad
//! keypos, ops on an unopened table, malformed objects).
//!
//! ## Findings
//!
//! Clean sweep: every deterministic probe is byte-identical to the pinned OTP.
//! A chunked `select/3` / `match/3` continuation embeds the compiled
//! match-spec, which DREAM now represents as an opaque `#Ref<>`-backed handle
//! exactly like OTP (the N5 magic-ref-repr residual is closed; see
//! `dreamvm-ets`). The full continuation term is still *not*
//! printed here -- it carries a node-local pid + ref whose decimal rendering is
//! not portable across VMs.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly) and DREAM must emit the identical lines.
//! Every probe reduces its result to a deterministic, node-independent shape
//! (lists sorted, exceptions caught to `{caught,C,E}`, refs/pids never printed).

mod support;

use std::path::Path;
use std::process::Command;
use support::{TempFile, executable_tempfile};

/// The dets-advanced driver escript. Each probe prints exactly one `<tag>|<term>`
/// line via `p/2`; results that could carry a non-portable artifact are
/// normalised inside the probe (lists `lists:sort`ed; exceptions caught to a
/// deterministic `{caught,C,E}`; no ref/pid is ever printed). Every table opens
/// under the test-owned workspace passed as the first escript argument.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    types(Dir),
    insert_new(Dir),
    update_counter(Dir),
    select_mapspec(Dir),
    select_delete(Dir),
    continuations(Dir),
    info_keys(Dir),
    keypos(Dir),
    folds(Dir),
    to_from_ets(Dir),
    traverse_break(Dir),
    open_file_1(Dir),
    persistence(Dir),
    errors(Dir),
    halt(0).

p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).

openf(Dir, Name, Opts) ->
    File = filename:join(Dir, atom_to_list(Name) ++ ".dets"),
    _ = file:delete(File),
    {ok, Name} = dets:open_file(Name, [{file, File} | Opts]),
    Name.

types(Dir) ->
    S = openf(Dir, t_set, [{type, set}]),
    dets:insert(S, [{k, 1}, {k, 2}]),
    p("set_dup_key", fun() -> lists:sort(dets:lookup(S, k)) end),
    dets:close(S),
    B = openf(Dir, t_bag, [{type, bag}]),
    dets:insert(B, [{k, 1}, {k, 2}, {k, 1}]),
    p("bag_dup_obj", fun() -> lists:sort(dets:lookup(B, k)) end),
    dets:close(B),
    D = openf(Dir, t_dbag, [{type, duplicate_bag}]),
    dets:insert(D, [{k, 1}, {k, 2}, {k, 1}]),
    p("dbag_dup_obj", fun() -> lists:sort(dets:lookup(D, k)) end),
    dets:close(D).

insert_new(Dir) ->
    T = openf(Dir, t_in, [{type, set}]),
    p("insert_new_fresh", fun() -> dets:insert_new(T, {a, 1}) end),
    p("insert_new_dup", fun() -> dets:insert_new(T, {a, 2}) end),
    p("insert_new_val", fun() -> dets:lookup(T, a) end),
    p("insert_new_list", fun() -> dets:insert_new(T, [{b, 1}, {c, 1}]) end),
    p("insert_new_list_conflict", fun() -> dets:insert_new(T, [{d, 1}, {a, 9}]) end),
    p("insert_new_after_conflict", fun() -> dets:lookup(T, d) end),
    dets:close(T).

update_counter(Dir) ->
    T = openf(Dir, t_uc, [{type, set}]),
    dets:insert(T, {c, 10}),
    p("uc_incr", fun() -> dets:update_counter(T, c, 5) end),
    p("uc_val", fun() -> dets:lookup(T, c) end),
    p("uc_tuple", fun() -> dets:update_counter(T, c, {2, 3}) end),
    p("uc_missing", fun() -> dets:update_counter(T, nope, 1) end),
    dets:close(T).

select_mapspec(Dir) ->
    T = openf(Dir, t_sm, [{type, set}]),
    dets:insert(T, [{1, #{a => 1, b => 2}}, {2, #{a => 3, b => 4}}, {3, #{a => 5}}]),
    MS = [{{'$1', #{a => '$2'}}, [], [{{'$1', '$2'}}]}],
    p("select_mappat", fun() -> lists:sort(dets:select(T, MS)) end),
    MS2 = [{{'$1', #{a => '$2', b => '$3'}}, [{'>', '$3', 2}], ['$1']}],
    p("select_mappat_guard", fun() -> lists:sort(dets:select(T, MS2)) end),
    dets:close(T).

select_delete(Dir) ->
    T = openf(Dir, t_sd, [{type, set}]),
    dets:insert(T, [{1, a}, {2, b}, {3, c}, {4, d}]),
    p("select_delete_n", fun() -> dets:select_delete(T, [{{'$1', '_'}, [{'>', '$1', 2}], [true]}]) end),
    p("select_delete_rest", fun() -> lists:sort(dets:match_object(T, '_')) end),
    dets:close(T),
    M = openf(Dir, t_sdm, [{type, set}]),
    dets:insert(M, [{1, #{role => admin}}, {2, #{role => user}}, {3, #{role => admin}}]),
    p("select_delete_map", fun() -> dets:select_delete(M, [{{'$1', #{role => admin}}, [], [true]}]) end),
    p("select_delete_map_rest", fun() -> lists:sort([K || {K, _} <- dets:match_object(M, '_')]) end),
    dets:close(M).

continuations(Dir) ->
    T = openf(Dir, t_cont, [{type, set}]),
    dets:insert(T, [{N, N * 10} || N <- lists:seq(1, 10)]),
    p("select_drain_all", fun() -> lists:sort(drain_select(dets:select(T, [{'_', [], ['$_']}], 3), [])) end),
    p("match_drain_all", fun() ->
        lists:sort([{K, V} || [K, V] <- drain_match(dets:match(T, {'$1', '$2'}, 3), [])])
    end),
    p("match_object_3_batch", fun() ->
        {L, C} = dets:match_object(T, '_', 4),
        {length(L), lists:sort(L ++ drain_match_object(dets:match_object(C), []))}
    end),
    dets:close(T).

drain_select('$end_of_table', Acc) -> Acc;
drain_select({L, C}, Acc) -> drain_select(dets:select(C), L ++ Acc).
drain_match('$end_of_table', Acc) -> Acc;
drain_match({L, C}, Acc) -> drain_match(dets:match(C), L ++ Acc).
drain_match_object('$end_of_table', Acc) -> Acc;
drain_match_object({L, C}, Acc) -> drain_match_object(dets:match_object(C), L ++ Acc).

info_keys(Dir) ->
    T = openf(Dir, t_inf, [{type, bag}, {keypos, 2}]),
    dets:insert(T, [{1, k1}, {2, k1}, {3, k2}]),
    p("info_type", fun() -> dets:info(T, type) end),
    p("info_keypos", fun() -> dets:info(T, keypos) end),
    p("info_size", fun() -> dets:info(T, size) end),
    p("info_no_keys", fun() -> dets:info(T, no_keys) end),
    p("info_no_objects", fun() -> dets:info(T, no_objects) end),
    p("info_no_slots_triple", fun() -> case dets:info(T, no_slots) of {_, _, _} -> triple; X -> X end end),
    p("info_filename_is_list", fun() -> is_list(dets:info(T, filename)) end),
    p("info_file_size_int", fun() -> is_integer(dets:info(T, file_size)) end),
    p("info_safe_fixed", fun() -> dets:info(T, safe_fixed) end),
    p("info_memory_eq_file_size", fun() -> dets:info(T, memory) =:= dets:info(T, file_size) end),
    p("info_access", fun() -> dets:info(T, access) end),
    p("info_auto_save", fun() -> dets:info(T, auto_save) end),
    p("info_owner_is_pid", fun() -> is_pid(dets:info(T, pid)) end),
    dets:close(T),
    A = openf(Dir, t_as, [{auto_save, 1000}]),
    p("info_auto_save_ms", fun() -> dets:info(A, auto_save) end),
    dets:close(A),
    I = openf(Dir, t_asi, [{auto_save, infinity}]),
    p("info_auto_save_inf", fun() -> dets:info(I, auto_save) end),
    dets:close(I).

keypos(Dir) ->
    T = openf(Dir, t_kp, [{type, set}, {keypos, 2}]),
    dets:insert(T, [{val_a, key1}, {val_b, key2}]),
    p("keypos_lookup", fun() -> dets:lookup(T, key1) end),
    p("keypos_first_next", fun() ->
        K1 = dets:first(T), K2 = dets:next(T, K1), lists:sort([K1, K2])
    end),
    dets:close(T).

folds(Dir) ->
    T = openf(Dir, t_fold, [{type, set}]),
    dets:insert(T, [{N, N} || N <- lists:seq(1, 5)]),
    p("foldl_sum", fun() -> dets:foldl(fun({_, V}, A) -> A + V end, 0, T) end),
    p("foldr_sum", fun() -> dets:foldr(fun({_, V}, A) -> A + V end, 0, T) end),
    dets:close(T).

to_from_ets(Dir) ->
    T = openf(Dir, t_te, [{type, set}]),
    dets:insert(T, [{a, 1}, {b, 2}, {c, 3}]),
    E = ets:new(e, [set]),
    p("to_ets", fun() -> dets:to_ets(T, E), lists:sort(ets:tab2list(E)) end),
    ets:insert(E, {d, 4}),
    T2 = openf(Dir, t_te2, [{type, set}]),
    p("from_ets", fun() -> dets:from_ets(T2, E), lists:sort(dets:match_object(T2, '_')) end),
    dets:close(T),
    dets:close(T2).

traverse_break(Dir) ->
    T = openf(Dir, t_tr, [{type, set}]),
    dets:insert(T, [{N, N * 2} || N <- lists:seq(1, 8)]),
    p("traverse_break", fun() ->
        dets:traverse(T, fun({K, _}) when K > 2 -> done; (O) -> {continue, O} end)
    end),
    dets:close(T).

open_file_1(Dir) ->
    File = filename:join(Dir, "of1.dets"),
    _ = file:delete(File),
    {ok, of1} = dets:open_file(of1, [{file, File}]),
    dets:insert(of1, {x, 42}),
    dets:close(of1),
    %% open_file/1 returns {ok, Ref} -- the ref is node-local, so feed it
    %% straight back rather than print it.
    p("open_file_1_roundtrip", fun() ->
        {ok, Ref} = dets:open_file(File),
        R = dets:lookup(Ref, x),
        dets:close(Ref),
        R
    end).

persistence(Dir) ->
    File = filename:join(Dir, "persist.dets"),
    _ = file:delete(File),
    {ok, pt} = dets:open_file(pt, [{file, File}, {type, set}]),
    dets:insert(pt, [{x, 1}, {y, 2}, {z, 3}]),
    dets:close(pt),
    {ok, pt2} = dets:open_file(pt2, [{file, File}]),
    p("reopen_lookup", fun() -> dets:lookup(pt2, y) end),
    p("reopen_size", fun() -> dets:info(pt2, size) end),
    p("reopen_type", fun() -> dets:info(pt2, type) end),
    p("reopen_all", fun() -> lists:sort(dets:match_object(pt2, '_')) end),
    dets:close(pt2).

errors(Dir) ->
    p("err_bad_type", fun() ->
        dets:open_file(et, [{file, filename:join(Dir, "et.dets")}, {type, banana}])
    end),
    p("err_bad_keypos", fun() ->
        dets:open_file(ek, [{file, filename:join(Dir, "ek.dets")}, {keypos, 0}])
    end),
    p("err_insert_unopened", fun() -> dets:insert(never_opened, {a, 1}) end),
    p("err_lookup_unopened", fun() -> dets:lookup(never_opened, a) end),
    V = openf(Dir, t_ev, [{keypos, 1}]),
    p("err_insert_empty_tuple", fun() -> dets:insert(V, {}) end),
    p("err_insert_not_tuple", fun() -> dets:insert(V, [not_a_tuple]) end),
    dets:close(V).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("dets-adv", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order. A result line is exactly
/// `<tag>|<term>` where `<tag>` is a non-empty lowercase / digit / underscore
/// token, which filters out any boot or compiler chatter.
fn run_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    work_dir: &Path,
    otp_root: &Path,
) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .arg(work_dir)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dets-advanced driver");
    String::from_utf8_lossy(&out.stdout)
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

/// Every advanced dets operation in the driver produces a byte-identical result
/// on DREAM (`dreamvm escript` -- real `dets.beam` over DREAM's `prim_file` + ETS +
/// match-spec machinery) and the pinned OTP (`escript`). OTP runs live as a sanity
/// gate; a baseline drift fails loudly rather than silently re-pinning.
///
/// This is the regression lock proving the recent ETS match-spec map-pattern
/// support carries through dets selects (`select_mappat` / `select_delete_map`),
/// that `update_counter/3`, `insert_new/2`, `info/2` key shapes, the chunked
/// `select/3` + `match/3` continuation drain, and the reopen-after-close
/// persistence round-trip all match C BEAM.
/// The number of `p/2` probes the driver prints. Exact, so a driver that died
/// part-way cannot pass the sanity gate on a truncated transcript.
const PROBE_LINES: usize = 55;

/// The driver's verdict tags in print order, so a renamed, reordered, or
/// dropped probe fails the gate even though two engines running the same
/// edited driver would still emit equal rows.
const PROBE_TAGS: [&str; PROBE_LINES] = [
    "set_dup_key",
    "bag_dup_obj",
    "dbag_dup_obj",
    "insert_new_fresh",
    "insert_new_dup",
    "insert_new_val",
    "insert_new_list",
    "insert_new_list_conflict",
    "insert_new_after_conflict",
    "uc_incr",
    "uc_val",
    "uc_tuple",
    "uc_missing",
    "select_mappat",
    "select_mappat_guard",
    "select_delete_n",
    "select_delete_rest",
    "select_delete_map",
    "select_delete_map_rest",
    "select_drain_all",
    "match_drain_all",
    "match_object_3_batch",
    "info_type",
    "info_keypos",
    "info_size",
    "info_no_keys",
    "info_no_objects",
    "info_no_slots_triple",
    "info_filename_is_list",
    "info_file_size_int",
    "info_safe_fixed",
    "info_memory_eq_file_size",
    "info_access",
    "info_auto_save",
    "info_owner_is_pid",
    "info_auto_save_ms",
    "info_auto_save_inf",
    "keypos_lookup",
    "keypos_first_next",
    "foldl_sum",
    "foldr_sum",
    "to_ets",
    "from_ets",
    "traverse_break",
    "open_file_1_roundtrip",
    "reopen_lookup",
    "reopen_size",
    "reopen_type",
    "reopen_all",
    "err_bad_type",
    "err_bad_keypos",
    "err_insert_unopened",
    "err_lookup_unopened",
    "err_insert_empty_tuple",
    "err_insert_not_tuple",
];

#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_dets_advanced_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_dets_advanced_matches_otp requires mise-pinned OTP");
        return;
    };
    let script = write_driver();
    let scratch = support::tempdir("dets-advanced");
    let otp_work = scratch.join("otp");
    let dream_work = scratch.join("dream");
    std::fs::create_dir(&otp_work).expect("create OTP dets workspace");
    std::fs::create_dir(&dream_work).expect("create DREAM dets workspace");

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_work,
        &otp_root,
    );
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: pinned OTP dets driver emitted {} lines (want {PROBE_LINES}); \
         the driver likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );
    let tags: Vec<&str> = otp_lines
        .iter()
        .map(|line| line.split_once('|').expect("result line").0)
        .collect();
    assert_eq!(
        tags, PROBE_TAGS,
        "pinned OTP dets driver tag inventory drifted:\n{}",
        otp_lines.join("\n")
    );

    // The chunked continuations must return every object and binding once,
    // not just the right total: the oracle's own rows pin the expected sets.
    let objects: Vec<String> = (1..=10).map(|n| format!("{{{n},{}}}", n * 10)).collect();
    for expected in [
        format!("select_drain_all|[{}]", objects.join(",")),
        format!("match_drain_all|[{}]", objects.join(",")),
        format!("match_object_3_batch|{{4,[{}]}}", objects.join(",")),
    ] {
        assert!(
            otp_lines.contains(&expected),
            "OTP oracle row missing: {expected}\n{}",
            otp_lines.join("\n")
        );
    }

    let dream_lines = run_driver(
        &support::dream_bin(),
        &["escript"],
        &script,
        &dream_work,
        &otp_root,
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM dets advanced-op result diverged from the pinned OTP \
         (a divergence routes into the DREAM file-I/O / BIF / ETS / interp layer, never dets.beam)"
    );
}
