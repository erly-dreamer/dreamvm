//! Differential sweep of mnesia FRAGMENTED TABLES (`mnesia_frag` /
//! `mnesia_frag_hash`, single-node) vs OTP 29.0.1.
//!
//! This is the third leg of the mnesia differential battery. Where
//! `dream_mnesia_advanced_diff` covers transactions / dirty ops / select over a
//! RAM schema and `dream_mnesia_deep_diff` covers backup / restore /
//! checkpoints / transform / subscribe over a disc schema, this sweep drives the
//! *fragmented-table* runtime: a table whose records are spread across N
//! physical fragments (`Tab`, `Tab_frag2`, ... `Tab_fragN`) keyed by a dynamic
//! hash of the record key.
//!
//! mnesia_frag runs as real OTP stdlib bytecode on DREAM, layered over DREAM's
//! ETS registry, the `dets` backend (disc_only_copies), `disc_log` (disc_copies),
//! the `file` BIFs, the match-spec machinery, and -- critically -- `erlang:phash2`,
//! which the default `mnesia_frag_hash` dynamic hash uses to route a key to a
//! fragment number. Any divergence therefore routes into the DREAM ETS / dets /
//! phash2 / BIF layer, never into `mnesia_frag.beam`. The likeliest real
//! divergences are (a) the key -> fragment hashing (a key landing in a different
//! fragment than C BEAM, which would mean phash2 or the dynamic-hash arithmetic
//! diverged), (b) the cross-fragment `select` / `match_object` missing records,
//! and (c) `change_table_frag(add_frag|del_frag)` failing to rehash and
//! redistribute the records. All three are asserted here.
//!
//! ## Surface covered
//!
//! Creation: `create_table` with `frag_properties` (`n_fragments`, `node_pool`,
//! and each of `n_ram_copies` / `n_disc_copies` / `n_disc_only_copies`), the
//! fragment-name scheme, `table_info(_, frag_properties|frag_hash|n_fragments|
//! base_table|foreign_key|frag_names|n_ram_copies|n_disc_copies|
//! n_disc_only_copies)`.
//! Access via the `mnesia_frag` activity-access-module: `write` / `read` /
//! `delete` / `match_object` / `select` / `foldl` routed through the frag module
//! in `transaction` and `sync_dirty` activities, the `frag_size` / `frag_dist`
//! introspection (which is only valid *inside* a frag activity).
//! The hash contract: `mnesia_frag_hash:key_to_frag_number/2` over a spread of
//! key shapes -- small ints, negatives, bignums, atoms, strings, binaries,
//! tuples, nested terms, lists, floats, maps -- asserted against the *physical*
//! fragment each key actually lands in (read with a plain `dirty_read` that
//! bypasses frag routing). This is the phash2-compatibility proof for the frag
//! layer.
//! Reshaping: `change_table_frag(add_frag, NodePool)` (split a fragment, records
//! rehash + redistribute) repeated until the dynamic hash has doubled several
//! times, and `change_table_frag(del_frag)` shrinking back down to a single
//! fragment -- each step asserting every record is still readable AND physically
//! sits in the fragment the new hash state predicts.
//! Persistence: disc_copies and disc_only_copies fragmented tables, proving the
//! per-fragment dets / disc_log files are written and read back correctly.
//!
//! ## Findings
//!
//! Every fragmented-table operation is byte-identical between DREAM and OTP
//! 29.0.1. The key -> fragment hashing matches exactly across all key shapes
//! (DREAM's `phash2` is bit-compatible, and the `mnesia_frag_hash` dynamic-hash
//! arithmetic runs as plain bytecode), so a given key lands in the same physical
//! fragment on both VMs; the cross-fragment `select` / `match_object` / `foldl`
//! return the same records; and `add_frag` / `del_frag` rehash and redistribute
//! the records identically, including the dynamic hash's split-point progression
//! across repeated doublings. No divergence surfaced -- the frag runtime is a
//! clean pass.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly rather than silently re-pinning) and then
//! DREAM is asserted to emit the identical lines. Every list result that could
//! carry hash-bucket order is `lists:sort`ed inside the probe, and the physical
//! placement is checked as a *set membership* assertion (predicted fragment ==
//! actual fragment) rather than relying on any traversal order.

use std::path::{Path, PathBuf};
use std::process::Command;

mod support;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The mnesia-frag driver escript. Takes the mnesia working directory as its
/// single argument so the harness can hand each VM a private, empty dir (mnesia
/// refuses `create_schema` over an existing one). Each probe prints exactly one
/// `<tag>|<term>` line; the harness compares DREAM's lines to OTP's.
///
/// Every list result is `lists:sort`ed and the key -> fragment placement check
/// is a set-membership assertion, so no non-portable hash-bucket order leaks in.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    application:set_env(mnesia, dir, Dir),
    %% disc schema so disc_copies / disc_only_copies fragments have somewhere to live.
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    create_and_introspect(),
    hash_placement(),
    cross_fragment_access(),
    add_frag_rehash(),
    del_frag_rehash(),
    compound_keys(),
    disc_fragments(),
    dirty_through_frag(),
    halt(0).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

%% Run a fun through the mnesia_frag activity-access-module (the frag router).
fragtx(F) -> mnesia:activity(transaction, F, [], mnesia_frag).
%% frag_size / frag_dist / n_fragments are only meaningful inside a frag activity.
ti(Tab, Item) -> fragtx(fun() -> mnesia:table_info(Tab, Item) end).
%% frag_state = {frag_state, ForeignKey, N, HashMod, HashState}; key_to_frag_number
%% wants the inner HashState (element 5).
hash_state(Tab) -> element(5, mnesia:table_info(Tab, frag_hash)).

frag_name(Tab, 1) -> Tab;
frag_name(Tab, N) -> list_to_atom(atom_to_list(Tab) ++ "_frag" ++ integer_to_list(N)).

%% Which physical fragment does Key actually sit in? Read each fragment table with
%% a PLAIN dirty_read so the frag router does not re-route us back through the hash.
phys_frags(Tab, Key, NFrag) ->
    [N || N <- lists:seq(1, NFrag), mnesia:dirty_read({frag_name(Tab, N), Key}) =/= []].

%% For every key, the fragment the hash predicts must equal the fragment it
%% physically lives in. Returns the list of mismatches (empty == perfect).
placement_mismatches(Tab, Keys) ->
    HS = hash_state(Tab),
    NFrag = ti(Tab, n_fragments),
    [{K, Predicted, Actual} ||
        K <- Keys,
        begin
            Predicted = mnesia_frag_hash:key_to_frag_number(HS, K),
            Actual = phys_frags(Tab, K, NFrag),
            Actual =/= [Predicted]
        end].

create_and_introspect() ->
    {atomic, ok} = mnesia:create_table(ft, [{attributes,[k,v]},
        {frag_properties, [{n_fragments, 4}, {node_pool, [node()]}]}]),
    p("frag_props", mnesia:table_info(ft, frag_properties)),
    p("frag_hash", mnesia:table_info(ft, frag_hash)),
    p("n_fragments", ti(ft, n_fragments)),
    p("base_table", ti(ft, base_table)),
    p("foreign_key", ti(ft, foreign_key)),
    p("frag_names", ti(ft, frag_names)),
    p("frag_dist_init", ti(ft, frag_dist)),
    p("frag_size_init", ti(ft, frag_size)).

hash_placement() ->
    %% write 1..20 through the frag router, then prove the key->fragment mapping
    %% AND the physical placement match OTP exactly.
    p("write_ret", fragtx(fun() -> [mnesia:write({ft, K, K*10}) || K <- lists:seq(1,20)], ok end)),
    HS = hash_state(ft),
    p("key_frags", [{K, mnesia_frag_hash:key_to_frag_number(HS, K)} || K <- lists:seq(1,20)]),
    p("frag_size", ti(ft, frag_size)),
    p("placement_mismatches", placement_mismatches(ft, lists:seq(1,20))).

cross_fragment_access() ->
    %% read every key back, then select / match / foldl ACROSS all fragments.
    p("read_all", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ft, K) || K <- lists:seq(1,20)]) end))),
    p("select_gt100", lists:sort(fragtx(fun() ->
        mnesia:select(ft, [{{ft,'$1','$2'}, [{'>','$2',100}], ['$_']}]) end))),
    p("match_count", length(fragtx(fun() -> mnesia:match_object(ft, {ft,'_','_'}, read) end))),
    p("match_sorted", lists:sort(fragtx(fun() -> mnesia:match_object(ft, {ft,'_','_'}, read) end))),
    p("foldl_sum", fragtx(fun() -> mnesia:foldl(fun({ft,_,V}, A) -> A+V end, 0, ft) end)),
    %% delete a few keys through the router; the rest stay put.
    p("delete_ret", fragtx(fun() -> [mnesia:delete({ft, K}) || K <- [3,7,11,15,19]], ok end)),
    p("after_delete", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ft, K) || K <- lists:seq(1,20)]) end))),
    p("size_after_delete", ti(ft, frag_size)),
    %% put them back so the rehash probes below see a full table.
    p("rewrite_ret", fragtx(fun() -> [mnesia:write({ft, K, K*10}) || K <- [3,7,11,15,19]], ok end)).

add_frag_rehash() ->
    %% add_frag splits a fragment: records must rehash + redistribute, and every
    %% key must still be readable AND physically in its new predicted fragment.
    p("add_frag", element(1, mnesia:change_table_frag(ft, {add_frag, [node()]}))),
    p("n_after_add", ti(ft, n_fragments)),
    p("size_after_add", ti(ft, frag_size)),
    HS = hash_state(ft),
    p("key_frags_after_add", [{K, mnesia_frag_hash:key_to_frag_number(HS, K)} || K <- lists:seq(1,20)]),
    p("read_after_add", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ft, K) || K <- lists:seq(1,20)]) end))),
    p("placement_after_add", placement_mismatches(ft, lists:seq(1,20))),
    %% repeated add_frag forces the dynamic hash to double several times.
    [mnesia:change_table_frag(ft, {add_frag, [node()]}) || _ <- lists:seq(1,5)],
    p("n_after_grow", ti(ft, n_fragments)),
    p("read_after_grow", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ft, K) || K <- lists:seq(1,20)]) end))),
    p("placement_after_grow", placement_mismatches(ft, lists:seq(1,20))).

del_frag_rehash() ->
    %% del_frag merges the last fragment back: records rehash down, all readable.
    [mnesia:change_table_frag(ft, del_frag) || _ <- lists:seq(1,7)],
    p("n_after_shrink", ti(ft, n_fragments)),
    p("read_after_shrink", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ft, K) || K <- lists:seq(1,20)]) end))),
    p("placement_after_shrink", placement_mismatches(ft, lists:seq(1,20))).

%% phash2 over many key shapes: the frag hash must agree with the physical
%% placement for tuples, binaries, strings, atoms, negatives, bignums, nested
%% terms, lists, floats and maps.
compound_keys() ->
    {atomic, ok} = mnesia:create_table(ck, [{attributes,[k,v]},
        {frag_properties, [{n_fragments, 6}, {node_pool, [node()]}]}]),
    Keys = [{a,1}, {a,2}, <<"hello">>, <<1,2,3>>, "string", foo, -42,
            123456789012345, {nested,{deep,[1,2,3]}}, [1,2,3], 3.14, #{x=>1}],
    fragtx(fun() -> [mnesia:write({ck, K, erlang:phash2(K)}) || K <- Keys], ok end),
    HS = hash_state(ck),
    p("ck_key_frags", [{K, mnesia_frag_hash:key_to_frag_number(HS, K)} || K <- Keys]),
    p("ck_readback", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(ck, K) || K <- Keys]) end))),
    p("ck_placement", placement_mismatches(ck, Keys)).

disc_fragments() ->
    {atomic, ok} = mnesia:create_table(dfr, [{attributes,[k,v]},
        {frag_properties, [{n_fragments, 4}, {node_pool, [node()]}, {n_disc_copies, 1}]}]),
    p("dfr_storage", mnesia:table_info(dfr, storage_type)),
    fragtx(fun() -> [mnesia:write({dfr, K, K}) || K <- lists:seq(1,30)], ok end),
    p("dfr_size", ti(dfr, frag_size)),
    p("dfr_read_all", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(dfr, K) || K <- lists:seq(1,30)]) end))),
    p("dfr_placement", placement_mismatches(dfr, lists:seq(1,30))),
    {atomic, ok} = mnesia:create_table(dofr, [{attributes,[k,v]},
        {frag_properties, [{n_fragments, 3}, {node_pool, [node()]}, {n_disc_only_copies, 1}]}]),
    p("dofr_storage", mnesia:table_info(dofr, storage_type)),
    fragtx(fun() -> [mnesia:write({dofr, K, K}) || K <- lists:seq(1,15)], ok end),
    p("dofr_size", ti(dofr, frag_size)),
    p("dofr_read_all", lists:sort(fragtx(fun() ->
        lists:flatten([mnesia:read(dofr, K) || K <- lists:seq(1,15)]) end))),
    p("dofr_placement", placement_mismatches(dofr, lists:seq(1,15))),
    %% n_*_copies introspection through the frag module.
    {atomic, ok} = mnesia:create_table(nc, [{attributes,[k,v]},
        {frag_properties, [{n_fragments, 3}, {node_pool, [node()]}, {n_ram_copies, 1}]}]),
    p("nc_n_ram", ti(nc, n_ram_copies)),
    p("nc_n_disc", ti(nc, n_disc_copies)),
    p("nc_n_disc_only", ti(nc, n_disc_only_copies)).

dirty_through_frag() ->
    p("dirty_read_routed", mnesia:activity(sync_dirty,
        fun() -> mnesia:read(ft, 7) end, [], mnesia_frag)),
    mnesia:activity(sync_dirty, fun() -> mnesia:write({ft, 99, 990}) end, [], mnesia_frag),
    p("dirty_write_read", mnesia:activity(sync_dirty,
        fun() -> mnesia:read(ft, 99) end, [], mnesia_frag)),
    %% the dirty-written key lands in its hash-predicted physical fragment too.
    p("dirty_placement", placement_mismatches(ft, [99])).
"#;

/// Write `body` to a fresh executable `.escript` under the temp dir.
fn write_script(stem: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-{stem}-{}-{nanos}.escript",
        std::process::id()
    ));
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

/// A fresh, empty mnesia working directory unique to (stem, pid, nanos). mnesia
/// refuses `create_schema/1` over a dir that already holds a schema, so every VM
/// that calls `create_schema` needs its own empty dir.
fn fresh_mnesia_dir(stem: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "dream-mnesia-{stem}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create mnesia dir");
    dir
}

/// Run `bin script mnesia_dir` (prefixing `escript` for the dream subcommand)
/// and return the `tag|term` result lines, in driver order. The escript compiler
/// can emit `%`-prefixed warnings; a result line is exactly `<tag>|<term>` with a
/// lowercase tag, so keep only those.
fn run_driver(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    mnesia_dir: &Path,
    otp_root: &Path,
) -> (Vec<String>, String) {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .arg(mnesia_dir)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn mnesia-frag driver");
    let lines = String::from_utf8_lossy(&out.stdout)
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
        .collect();
    (lines, String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Every fragmented-table operation in the driver produces a byte-identical
/// result on DREAM (`dreamvm escript` -- real `mnesia_frag.beam` over DREAM's ETS +
/// dets + phash2 + file BIFs) and OTP 29.0.1 (`escript`). OTP runs live as a
/// sanity gate; a baseline drift fails loudly rather than silently re-pinning.
///
/// The load-bearing probes are `key_frags` / `placement_mismatches` (the
/// key -> fragment hashing matches AND each key physically lands in its predicted
/// fragment), `select_gt100` / `match_sorted` (the cross-fragment query returns
/// every matching record), and `placement_after_add` / `placement_after_grow` /
/// `placement_after_shrink` (`add_frag` / `del_frag` rehash and redistribute the
/// records the same as C BEAM). All three are the divergences this sweep was
/// written to catch; all three are clean.
#[test]
fn dream_mnesia_frag_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_mnesia_frag_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_script("mnesia-frag", DRIVER);

    // Sanity gate: OTP 29.0.1 must run the whole driver and emit a non-trivial
    // set of result lines. An empty result means the driver itself broke.
    let otp_dir = fresh_mnesia_dir("frag-otp");
    let (otp_lines, _otp_stderr) = run_driver(
        &otp_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_dir,
        &otp_root,
    );
    assert!(
        otp_lines.len() >= 40,
        "sanity: OTP 29.0.1 mnesia-frag driver emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_dir = fresh_mnesia_dir("frag-dream");
    let (dream_lines, dream_stderr) =
        run_driver(&dream_bin(), &["escript"], &script, &dream_dir, &otp_root);

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_dir_all(&otp_dir);
    let _ = std::fs::remove_dir_all(&dream_dir);

    // Truncation-aware compare (the shared audit helper): a short/empty DREAM
    // side reports "DREAM run truncated" + the captured stderr -- the
    // 2026-07-12 saturated-sweep failure was EMPTY dream output (the escript
    // died at startup under load) and a bare list diff said nothing useful.
    support::assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream_stderr,
        "DREAM mnesia fragmented-table battery (a genuine divergence routes into \
         the DREAM ETS / dets / phash2 / BIF layer, never mnesia_frag.beam)",
    );
}
