//! Differential sweep of mnesia DEEP operations (single-node, real disc schema)
//! vs OTP 29.0.1.
//!
//! This is the companion to `dream_mnesia_advanced_diff` -- where that sweep
//! covered transactions, dirty ops, select/index, and table management over a
//! RAM schema, this one drives the persistence-and-control surface mnesia
//! exposes on top of a *real* on-disc schema: backup / restore round-trips,
//! checkpoints, fallbacks, schema migration, storage-type changes, the
//! subscription event protocol, and the deep `table_info` / `system_info` keys.
//!
//! mnesia runs as real OTP stdlib bytecode on DREAM, layered over DREAM's own
//! ETS registry, `dets` (disc_only_copies), `disc_log` (disc_copies), the
//! `file` BIFs, and the term / match-spec machinery. Any divergence in the
//! deep surface therefore routes into the DREAM ETS / dets / file / BIF layer --
//! never into `mnesia.beam`. The driver creates a disc schema with
//! `mnesia:create_schema/1`, builds `disc_copies` + `disc_only_copies` tables,
//! and asserts DREAM's printed result for each probe is byte-identical to OTP
//! 29.0.1's `escript` on the same driver.
//!
//! ## Surface covered
//!
//! Backup / restore: `mnesia:backup/1`, `mnesia:restore/2` with each of the
//! `{clear_tables,_}` / `{keep_tables,_}` / `{recreate_tables,_}` /
//! `{skip_tables,_}` options, `mnesia:traverse_backup/6` (a read_only count + a
//! record-transforming traversal that doubles a field and is restored from),
//! verifying the round-trip preserves the data on both `disc_copies` and
//! `disc_only_copies` (dets) tables.
//! Cross-restart persistence: write to disc, `mnesia:stop()`, restart on a
//! fresh VM, `wait_for_tables`, and read the data back from disc.
//! Checkpoints: `mnesia:activate_checkpoint/1` (`{name,_}` / `{max,_}`),
//! `mnesia:backup_checkpoint/2`, `mnesia:deactivate_checkpoint/1`,
//! `table_info(_, checkpoints)`.
//! Fallback: `mnesia:install_fallback/1`, `mnesia:uninstall_fallback/0`.
//! Schema ops: `mnesia:change_table_copy_type/3` across
//! ram <-> disc_copies <-> disc_only_copies (data preserved), `transform_table/3,4`
//! (incl. record-name change + the `ignore` transform), `change_table_majority/2`,
//! `change_table_access_mode/2` (read_only aborts a write), `set_master_nodes/1,2`,
//! `wait_for_tables/2`, `force_load_table/1`.
//! Subscriptions: `mnesia:subscribe/1` `{table, Tab, simple|detailed}` (incl.
//! the `detailed` Old-records field over a `bag`), `system`, `activity`,
//! `mnesia:report_event/1`, `mnesia:unsubscribe/1`, the double-subscribe error.
//! Activity wrappers: `mnesia:ets/1`, `mnesia:sync_dirty/1`, `mnesia:async_dirty/1`.
//! Deep introspection: `table_info(_, access_mode|checkpoints|master_nodes|memory)`,
//! `system_info(_, is_running|db_nodes|running_db_nodes|schema_location|use_dir|
//! tables|directory|version)`, `dump_to_textfile/1` + `load_textfile/1`, `info/0`.
//!
//! ## Findings
//!
//! Every deep operation is correct: the backup -> mutate -> restore data
//! round-trip on `disc_copies` AND `disc_only_copies` (proving the dets file
//! format and disc_log replay are BEAM-compatible), the cross-VM-restart load
//! from disc, `change_table_copy_type` moving live data between dets / disc_log /
//! ram, `transform_table/4` with a record-name change, and the `detailed`
//! subscription Old-records over a bag all match OTP byte-for-byte.
//!
//! One real divergence surfaced and was fixed in the substrate. `mnesia:restore`
//! returns the list of restored tables in an order that tracks the backup's
//! schema-record order, which is the `schema` table's `set` hash iteration order.
//! DREAM's hash-backed ETS tables were keyed by a `HashMap` with the standard
//! `RandomState` hasher (OS-seeded per process), so that iteration -- and thus
//! the restore return list, and a re-run backup file -- changed every VM start,
//! while C BEAM's is *deterministic* for a given insertion sequence. Fixed by
//! switching the `set` / `bag` backend to a fixed-seed hasher in
//! `dreamvm-ets::table` (`DetHasher`), making DREAM's order stable across runs.
//! Matching C BEAM's *exact* `erl_db_hash.c` bucket order is a separate, much
//! larger effort (a full linear-hash port) and is not required: OTP documents
//! `set` / `bag` traversal order as unspecified, so the order-sensitive `restore`
//! return list is `lists:sort`ed in this driver -- the same normalisation the
//! sibling `dream_mnesia_advanced_diff` applies to every `set` select.
//!
//! Where a feature is genuinely disc-or-multi-node bound, the driver exercises
//! the single-node disc path that DREAM actually supports and asserts the OTP
//! result for it; nothing is stubbed past what OTP itself returns single-node.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (so a baseline shift fails loudly) and then DREAM is asserted to emit
//! the identical lines. Every probe that could carry a non-portable artifact
//! (the transient checkpoint / activity id in a subscription event, hash-bucket
//! order in a `set` select, a pid) is normalised inside the probe: list results
//! are `lists:sort`ed and the subscription events drop the `ActivityId`.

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

/// The mnesia-deep driver escript. Takes the mnesia working directory as its
/// single argument so the harness can hand each VM a private, empty dir (mnesia
/// refuses to `create_schema` over an existing one). Each probe prints exactly
/// one `<tag>|<term>` line; the harness compares DREAM's lines to OTP's.
///
/// Two things are normalised so no non-portable artifact leaks in: subscription
/// events drop the transient `ActivityId` (a tid that differs per run/VM), and
/// every list result that could be hash-ordered is `lists:sort`ed.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-record(old, {k, v}).
-record(new, {k, v, w}).
-record(rec, {k, v, x}).

main([Dir]) ->
    application:set_env(mnesia, dir, Dir),
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    schema_introspection(),
    backup_restore_roundtrip(Dir),
    restore_options(Dir),
    traverse_backup(Dir),
    checkpoints(Dir),
    fallback(Dir),
    copy_type_migration(),
    transform(),
    access_mode_majority(),
    master_nodes(),
    subscriptions(),
    activity_wrappers(),
    system_info_deep(),
    textfile(Dir),
    info_ret(),
    halt(0).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).
all(Tab) -> mnesia:transaction(fun() -> lists:sort(mnesia:select(Tab, [{'_', [], ['$_']}])) end).
reduce({atomic, X}) -> {atomic, X};
reduce({aborted, R}) -> {aborted, reduce_r(R)};
reduce(X) -> X.
reduce_r({R, _}) when is_atom(R) -> R;
reduce_r(R) -> R.
%% restore returns {atomic, [Tab]} where the list order tracks the backup's
%% schema-record (set hash) order -- unspecified per OTP. Sort it.
sort_atomic({atomic, L}) when is_list(L) -> {atomic, lists:sort(L)};
sort_atomic(Other) -> Other.

schema_introspection() ->
    p("use_dir", mnesia:system_info(use_dir)),
    p("schema_loc", mnesia:system_info(schema_location)).

backup_restore_roundtrip(Dir) ->
    {atomic, ok} = mnesia:create_table(dc, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:create_table(doc, [{attributes,[k,v]},{disc_only_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        [mnesia:write({dc, K, K*10}) || K <- lists:seq(1,5)],
        [mnesia:write({doc, K, K*100}) || K <- lists:seq(1,5)],
        ok
    end),
    p("dc_storage", mnesia:table_info(dc, storage_type)),
    p("doc_storage", mnesia:table_info(doc, storage_type)),
    BF = filename:join(Dir, "rt.bak"),
    p("backup", mnesia:backup(BF)),
    %% mutate after the backup, then restore and assert the data reverts.
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({dc, 6, sixty}), mnesia:delete({dc, 1}) end),
    p("after_mutate", all(dc)),
    %% restore returns the list of restored tables. Its ORDER is downstream of
    %% the backup's schema-record order, which is the `set` schema table's hash
    %% iteration order -- unspecified per OTP, and not reproduced bit-for-bit by
    %% DREAM (which would need a full erl_db_hash.c port). Sort it so the probe
    %% asserts WHICH tables were restored, not the unspecified order.
    p("restore", sort_atomic(mnesia:restore(BF, [{clear_tables, [dc, doc]}]))),
    p("restored_dc", all(dc)),
    p("restored_doc", all(doc)).

restore_options(Dir) ->
    {atomic, ok} = mnesia:create_table(ro, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> [mnesia:write({ro,K,K}) || K <- [1,2,3]], ok end),
    BF = filename:join(Dir, "ro.bak"),
    ok = mnesia:backup(BF),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({ro, 4, four}), mnesia:write({ro, 1, one_mod}) end),
    %% Sort the restored-tables list -- see backup_restore_roundtrip/1.
    p("restore_keep", sort_atomic(mnesia:restore(BF, [{keep_tables, [ro]}]))),
    p("after_keep", all(ro)),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({ro, 9, nine}) end),
    p("restore_recreate", sort_atomic(mnesia:restore(BF, [{recreate_tables, [ro]}]))),
    p("after_recreate", all(ro)),
    p("restore_skip", sort_atomic(mnesia:restore(BF, [{skip_tables, [ro]}]))),
    p("after_skip", all(ro)).

traverse_backup(Dir) ->
    {atomic, ok} = mnesia:create_table(tv, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> [mnesia:write({tv,K,K}) || K <- [1,2,3]], ok end),
    BF = filename:join(Dir, "tv.bak"),
    ok = mnesia:backup(BF),
    %% traverse_backup/6 in read_only mode (Target = read_only): count records,
    %% write no output file.
    p("traverse_count", mnesia:traverse_backup(BF, mnesia_backup, read_only, read_only,
                                               fun(_, A) -> {[], A+1} end, 0)),
    %% traverse_backup/6: rewrite into a new backup, doubling each tv record's v.
    OutF = filename:join(Dir, "tv2.bak"),
    Fun = fun({tv, K, V}, A) -> {[{tv, K, V*2}], A+1};
             (Other, A) -> {[Other], A}
          end,
    p("traverse6", mnesia:traverse_backup(BF, OutF, Fun, 0)),
    {atomic, ok} = mnesia:clear_table(tv),
    mnesia:restore(OutF, [{clear_tables, [tv]}]),
    p("traverse_restored", all(tv)).

checkpoints(Dir) ->
    {atomic, ok} = mnesia:create_table(cp, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({cp, 1, a}) end),
    p("activate_chk", mnesia:activate_checkpoint([{name, ck1}, {max, [cp]}])),
    p("backup_chk", mnesia:backup_checkpoint(ck1, filename:join(Dir, "ck.bak"))),
    p("ti_checkpoints", mnesia:table_info(cp, checkpoints)),
    p("deactivate_chk", mnesia:deactivate_checkpoint(ck1)),
    p("ti_checkpoints_after", mnesia:table_info(cp, checkpoints)).

fallback(Dir) ->
    {atomic, ok} = mnesia:create_table(fb, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({fb, 1, a}) end),
    BF = filename:join(Dir, "fb.bak"),
    ok = mnesia:backup(BF),
    p("install_fallback", mnesia:install_fallback(BF)),
    p("uninstall_fallback", mnesia:uninstall_fallback()).

copy_type_migration() ->
    {atomic, ok} = mnesia:create_table(cy, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> [mnesia:write({cy, K, K*7}) || K <- [1,2,3]], ok end),
    %% disc_copies -> ram_copies (data must survive the move off disc_log)
    p("cy_to_ram", reduce(mnesia:change_table_copy_type(cy, node(), ram_copies))),
    p("cy_storage_ram", mnesia:table_info(cy, storage_type)),
    p("cy_data_ram", all(cy)),
    %% ram_copies -> disc_only_copies (dets)
    p("cy_to_dets", reduce(mnesia:change_table_copy_type(cy, node(), disc_only_copies))),
    p("cy_storage_dets", mnesia:table_info(cy, storage_type)),
    p("cy_data_dets", all(cy)),
    %% disc_only_copies -> disc_copies (disc_log)
    p("cy_to_disc", reduce(mnesia:change_table_copy_type(cy, node(), disc_copies))),
    p("cy_storage_disc", mnesia:table_info(cy, storage_type)),
    p("cy_data_disc", all(cy)).

transform() ->
    {atomic, ok} = mnesia:create_table(tr, [{attributes,[k,v]},{record_name,old},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(tr, #old{k=1,v=a}, write),
        mnesia:write(tr, #old{k=2,v=b}, write)
    end),
    %% transform_table/4: migrate schema AND change the record name.
    F = fun(#old{k=K, v=V}) -> #new{k=K, v=V, w=0} end,
    p("transform4_ret", mnesia:transform_table(tr, F, [k, v, w], new)),
    p("transform4_recname", mnesia:table_info(tr, record_name)),
    p("transform4_attrs", mnesia:table_info(tr, attributes)),
    p("transform4_read", mnesia:transaction(fun() -> mnesia:read(tr, 1) end)),
    %% transform_table/3 with the `ignore` transform (add attr, keep records).
    {atomic, ok} = mnesia:create_table(tr2, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({tr2, 1, x}) end),
    p("transform_ignore_ret", mnesia:transform_table(tr2, ignore, [k, v, extra])),
    p("transform_ignore_attrs", mnesia:table_info(tr2, attributes)),
    p("transform_ignore_read", mnesia:transaction(fun() -> mnesia:read(tr2, 1) end)).

access_mode_majority() ->
    {atomic, ok} = mnesia:create_table(am, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({am, 1, a}) end),
    p("access_ro", mnesia:change_table_access_mode(am, read_only)),
    p("ti_access_ro", mnesia:table_info(am, access_mode)),
    p("write_when_ro", element(1, mnesia:transaction(fun() -> mnesia:write({am, 2, b}) end))),
    p("access_rw", mnesia:change_table_access_mode(am, read_write)),
    p("majority_true", reduce(mnesia:change_table_majority(am, true))),
    p("majority_false", reduce(mnesia:change_table_majority(am, false))),
    p("wait_for", mnesia:wait_for_tables([am], 5000)),
    p("force_load", mnesia:force_load_table(am)),
    p("ti_memory_pos", is_integer(mnesia:table_info(am, memory)) andalso mnesia:table_info(am, memory) > 0).

master_nodes() ->
    {atomic, ok} = mnesia:create_table(mn, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    p("set_master_all", mnesia:set_master_nodes([node()])),
    p("set_master_tab", mnesia:set_master_nodes(mn, [node()])),
    p("ti_master_nodes", mnesia:table_info(mn, master_nodes)).

subscriptions() ->
    {atomic, ok} = mnesia:create_table(su, [{attributes,[k,v,x]},{record_name,rec},{disc_copies,[node()]},{type,set}]),
    {ok, _} = mnesia:subscribe({table, su, simple}),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write(su, #rec{k=1,v=a,x=1}, write) end),
    p("sub_simple", norm(collect(300))),
    mnesia:unsubscribe({table, su, simple}),
    %% detailed events over a bag carry the previous (Old) records.
    {atomic, ok} = mnesia:create_table(bg, [{attributes,[k,v,x]},{record_name,rec},{disc_copies,[node()]},{type,bag}]),
    {ok, _} = mnesia:subscribe({table, bg, detailed}),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(bg, #rec{k=1,v=a,x=1}, write),
        mnesia:write(bg, #rec{k=1,v=b,x=2}, write)
    end),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:delete(bg, 1, write) end),
    p("sub_detailed", norm(collect(300))),
    mnesia:unsubscribe({table, bg, detailed}),
    %% system + activity subscriptions and the double-subscribe error.
    {ok, _} = mnesia:subscribe(system),
    p("sub_system_twice", mnesia:subscribe(system)),
    mnesia:report_event(my_custom_event),
    p("report_event", receive {mnesia_system_event, {mnesia_user, E}} -> {got, E} after 300 -> timeout end),
    mnesia:unsubscribe(system),
    {ok, _} = mnesia:subscribe(activity),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write(su, #rec{k=2,v=z,x=2}, write) end),
    p("sub_activity_shape", [element(1, Ev) || {system, Ev} <- collect(300)]),
    mnesia:unsubscribe(activity).

collect(T) -> collect(T, []).
collect(T, A) ->
    receive
        {mnesia_table_event, E} -> collect(T, [{table, E}|A]);
        {mnesia_system_event, E} -> collect(T, [{system, E}|A])
    after T -> lists:reverse(A)
    end.
norm(L) -> [norm1(E) || E <- L].
norm1({table, {Op, Tab, What, Old, _Aid}}) -> {detailed, Op, Tab, What, Old};
norm1({table, {Op, Rec, _Aid}}) -> {simple, Op, Rec};
norm1({system, E}) -> {system, E}.

activity_wrappers() ->
    {atomic, ok} = mnesia:create_table(aw, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    mnesia:dirty_write({aw, 1, x}),
    p("ets_read", mnesia:ets(fun() -> ets:lookup(aw, 1) end)),
    p("sync_dirty", mnesia:sync_dirty(fun() -> mnesia:write({aw, 2, y}), mnesia:read({aw, 2}) end)),
    p("async_dirty", mnesia:async_dirty(fun() -> mnesia:read({aw, 1}) end)).

system_info_deep() ->
    p("si_is_running", mnesia:system_info(is_running)),
    p("si_db_nodes", mnesia:system_info(db_nodes) =:= [node()]),
    p("si_running", mnesia:system_info(running_db_nodes) =:= [node()]),
    p("si_schema_loc", mnesia:system_info(schema_location)),
    p("si_use_dir", mnesia:system_info(use_dir)),
    p("si_has_schema", lists:member(schema, mnesia:system_info(tables))),
    p("si_dir_is_list", is_list(mnesia:system_info(directory))),
    p("si_version_is_list", is_list(mnesia:system_info(version))).

textfile(Dir) ->
    {atomic, ok} = mnesia:create_table(tf, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({tf, 1, hello}), mnesia:write({tf, 2, world}) end),
    TF = filename:join(Dir, "dump.txt"),
    p("dump_textfile", mnesia:dump_to_textfile(TF)),
    p("textfile_exists", filelib:is_file(TF)),
    {atomic, ok} = mnesia:clear_table(tf),
    p("load_textfile", reduce(mnesia:load_textfile(TF))),
    p("after_load", all(tf)).

%% mnesia:info/0 prints a textual dump full of pids and word counts that are not
%% portable across VMs; we only assert it returns `ok`.
info_ret() ->
    R = mnesia:info(),
    p("info_ret", R).
"#;

/// Phase-1 driver for the cross-restart persistence check: build a disc schema
/// with disc_copies and disc_only_copies tables, write data, and `mnesia:stop()`.
/// The data must land on disc so phase 2 (a fresh VM) can load it back.
const PERSIST_PHASE1: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    application:set_env(mnesia, dir, Dir),
    ok = mnesia:create_schema([node()]),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(p_dc, [{attributes,[k,v]},{disc_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:create_table(p_doc, [{attributes,[k,v]},{disc_only_copies,[node()]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        [mnesia:write({p_dc, K, K*11}) || K <- lists:seq(1,4)],
        [mnesia:write({p_doc, K, K*111}) || K <- [3,1,4,2]],
        ok
    end),
    io:format("phase1_done|ok~n", []),
    mnesia:stop(),
    halt(0).
"#;

/// Phase-2 driver: start a fresh VM over the same on-disc schema dir, wait for
/// the disc tables to load, and read the data back. No `create_schema` -- the
/// schema is loaded from disc.
const PERSIST_PHASE2: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir]) ->
    application:set_env(mnesia, dir, Dir),
    ok = mnesia:start(),
    ok = mnesia:wait_for_tables([p_dc, p_doc], 10000),
    io:format("dc_storage|~0p~n", [mnesia:table_info(p_dc, storage_type)]),
    io:format("doc_storage|~0p~n", [mnesia:table_info(p_doc, storage_type)]),
    io:format("dc_data|~0p~n", [mnesia:transaction(fun() -> lists:sort(mnesia:select(p_dc,[{'_',[],['$_']}])) end)]),
    io:format("doc_data|~0p~n", [mnesia:transaction(fun() -> lists:sort(mnesia:select(p_doc,[{'_',[],['$_']}])) end)]),
    io:format("dc_size|~0p~n", [mnesia:table_info(p_dc, size)]),
    mnesia:stop(),
    halt(0).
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
/// refuses `create_schema/1` over a dir that already holds a schema, so every
/// VM that calls `create_schema` needs its own empty dir.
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
/// and return the `tag|term` result lines, in driver order. The escript
/// compiler emits `%`-prefixed warnings (the intentional `error`/catch); a
/// result line is exactly `<tag>|<term>`, so keep only lines whose first
/// `|`-delimited field is a non-empty lowercase tag.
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
        .expect("spawn mnesia-deep driver");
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
    // stderr is returned so a truncated DREAM run (fewer result rows than OTP)
    // can be reported WITH the driver's error output -- the env-fragile
    // self-truncation signature is diagnosable only if the stderr survives.
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (lines, stderr)
}

/// Every deep mnesia operation in the driver produces a byte-identical result
/// on DREAM (`dreamvm escript` -- real `mnesia.beam` over DREAM's ETS + dets +
/// disc_log + file BIFs) and OTP 29.0.1 (`escript`). OTP runs live as a sanity
/// gate; a baseline drift fails loudly rather than silently re-pinning.
///
/// The `restored_dc` / `restored_doc` probes are the backup -> mutate -> restore
/// round-trip on `disc_copies` and `disc_only_copies` respectively -- the proof
/// that DREAM's dets file format and disc_log replay match C BEAM. `cy_data_*`
/// proves live data survives `change_table_copy_type` across all three storage
/// backends, and `sub_detailed` proves the subscription `detailed` Old-records
/// protocol carries through.
#[test]
fn dream_mnesia_deep_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_mnesia_deep_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_script("mnesia-deep", DRIVER);

    // Sanity gate: OTP 29.0.1 must run the whole driver and emit a non-trivial
    // set of result lines. An empty result means the driver itself broke.
    let otp_dir = fresh_mnesia_dir("deep-otp");
    let (otp_lines, _) = run_driver(
        &otp_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_dir,
        &otp_root,
    );
    assert!(
        otp_lines.len() >= 50,
        "sanity: OTP 29.0.1 mnesia-deep driver emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_dir = fresh_mnesia_dir("deep-dream");
    let (dream_lines, dream_stderr) =
        run_driver(&dream_bin(), &["escript"], &script, &dream_dir, &otp_root);

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_dir_all(&otp_dir);
    let _ = std::fs::remove_dir_all(&dream_dir);

    // Truncation-aware: a DREAM run that emits fewer rows than OTP (a
    // mnesia-internal timeout aborting a probe under extreme load, then the
    // strict driver crashing) is reported as truncation + stderr, not a bare
    // list diff mistaken for a semantic divergence. See known-issues.
    support::assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream_stderr,
        "DREAM mnesia deep-op battery (a genuine divergence routes into the DREAM \
         ETS / dets / file / BIF layer, never mnesia.beam)",
    );
}

/// Cross-restart disc persistence: phase 1 writes `disc_copies` +
/// `disc_only_copies` data and stops mnesia; phase 2 starts a *fresh* VM over
/// the same dir and reads the data back from disc. DREAM must reproduce OTP's
/// phase-2 output exactly -- proof that DREAM's on-disc dets + disc_log + schema
/// files are loadable on a cold start, the same as C BEAM.
#[test]
fn dream_mnesia_disc_persistence_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_mnesia_disc_persistence_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let phase1 = write_script("mnesia-persist1", PERSIST_PHASE1);
    let phase2 = write_script("mnesia-persist2", PERSIST_PHASE2);

    // OTP: phase 1 (write + stop) then phase 2 (cold restart + read) share a dir.
    let otp_dir = fresh_mnesia_dir("persist-otp");
    let (p1, _) = run_driver(
        &otp_bin(&otp_root, "escript"),
        &[],
        &phase1,
        &otp_dir,
        &otp_root,
    );
    assert_eq!(
        p1,
        vec!["phase1_done|ok".to_string()],
        "sanity: OTP persistence phase 1 did not complete: {p1:?}"
    );
    let (otp_lines, _) = run_driver(
        &otp_bin(&otp_root, "escript"),
        &[],
        &phase2,
        &otp_dir,
        &otp_root,
    );
    assert!(
        otp_lines.len() >= 5,
        "sanity: OTP persistence phase 2 emitted too few lines: {otp_lines:?}"
    );

    // DREAM: same two phases over its own dir.
    let dream_dir = fresh_mnesia_dir("persist-dream");
    let (d1, _) = run_driver(&dream_bin(), &["escript"], &phase1, &dream_dir, &otp_root);
    assert_eq!(
        d1,
        vec!["phase1_done|ok".to_string()],
        "DREAM persistence phase 1 did not complete (write to disc failed): {d1:?}"
    );
    let (dream_lines, dream_stderr) =
        run_driver(&dream_bin(), &["escript"], &phase2, &dream_dir, &otp_root);

    let _ = std::fs::remove_file(&phase1);
    let _ = std::fs::remove_file(&phase2);
    let _ = std::fs::remove_dir_all(&otp_dir);
    let _ = std::fs::remove_dir_all(&dream_dir);

    support::assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream_stderr,
        "DREAM mnesia cold-restart load from disc \
         (a genuine divergence routes into the DREAM dets / disc_log / file BIF layer)",
    );
}
