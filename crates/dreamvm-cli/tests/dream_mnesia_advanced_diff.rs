//! Differential sweep of mnesia ADVANCED operations (single-node, RAM schema)
//! vs OTP 29.0.1.
//!
//! mnesia runs as real OTP stdlib bytecode on DREAM, layered over DREAM's own
//! ETS registry + the term/select/match-spec machinery. Any divergence in the
//! advanced surface therefore routes into the DREAM BIF / ETS / interp layer --
//! never into `mnesia.beam`. This test drives the whole stack end-to-end through
//! `dream escript` (the real bytecode path: `mnesia:start()` over RAM schema,
//! its supervisor tree, transactions, dirty ops, indexes, select/match-spec,
//! qlc) and asserts DREAM's printed result for each probe is byte-identical to
//! OTP 29.0.1's `escript` on the same driver.
//!
//! ## Surface covered
//!
//! Transactions: `transaction/1` commit, `abort/1`, exception-abort + rollback,
//! nested transactions, the `{atomic,_}`/`{aborted,_}` returns; `read/2`,
//! `write/3`, `delete/3`, `delete_object/3`, `match_object/3`, `select/2,3`
//! (match-spec, guards, map patterns, continuations), `index_read/3`, `wread/1`,
//! `first/1`/`next/2`/`last/1`/`prev/2`, `foldl/foldr`, `all_keys/1`.
//! Dirty ops: `dirty_read`, `dirty_write`, `dirty_delete`, `dirty_match_object`,
//! `dirty_select`, `dirty_index_read`, `dirty_first`, `dirty_update_counter/3`.
//! Table management: `create_table/2` (`set`/`bag`/`ordered_set`, `{index,_}`,
//! `{record_name,_}`), `clear_table/1`, `delete_table/1`, `add_table_index/2`,
//! `del_table_index/2`, `transform_table/3`, `table_info/2` shapes.
//! Activity: `activity/2,4`, `sync_transaction/1`, `async_dirty`, `ets`.
//! qlc: `qlc:q`/`qlc:e` (parse-transformed) over a mnesia table.
//!
//! ## The divergence this sweep fixed
//!
//! `mnesia:add_table_index/2` then `del_table_index/2` crashed DREAM with a
//! FATAL schema-update error: `mnesia_index:delete_transient_index/3` (run in
//! the dumper process, NOT the index-table owner) calls `ets:delete/1` on the
//! transient (`public`) index ETS table, and DREAM's `ets:delete/1` rejected
//! every non-owner regardless of protection. OTP's `ets_delete_1` fetches with
//! `DB_BIF_GET_TABLE(tb, DB_WRITE, ...)` where `DB_WRITE == DB_PUBLIC`: a public
//! table is destroyable by any process (OTP transfers ownership to the caller),
//! only protected/private tables are owner-restricted. Fixed in
//! `dreamvm-ets::EtsRegistry::delete` (gate on write-access, not ownership).
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. The test runs OTP live as a
//! sanity gate (so a baseline shift fails loudly) and then asserts DREAM emits
//! the identical lines. Every probe sorts its output and reduces exceptions to a
//! deterministic shape so no hash-order or pid/stacktrace artifact leaks in.

use std::path::{Path, PathBuf};
use std::process::Command;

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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// The mnesia-advanced driver escript. Each probe prints exactly one
/// `<tag>|<term>` line; the harness compares DREAM's lines to OTP's. Everything
/// that could carry a non-portable artifact (hash-bucket order in a `set`
/// select, an exception stacktrace, a pid) is normalised inside the probe:
/// list results are `lists:sort`ed, the abort-on-exception probe extracts just
/// the reason atom, and continuation batches over a `set` collect-then-sort.
///
/// `qlc:q/1` uses the `qlc.hrl` parse-transform; an escript's source-mode forms
/// run through the compiler, so the include + transform apply normally.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -mnesia schema_location ram -noshell
-include_lib("stdlib/include/qlc.hrl").
-record(rec, {k, v, x}).

main(_) ->
    application:set_env(mnesia, schema_location, ram),
    ok = mnesia:start(),
    set_table(),
    bag_table(),
    ordered_set_table(),
    index_ops(),
    select_ops(),
    select_cont_ordered(),
    transaction_abort(),
    nested_txn(),
    dirty_ops(),
    counter_ops(),
    iteration(),
    fold_ops(),
    table_info_shapes(),
    table_mgmt(),
    transform_table(),
    activity_ctx(),
    qlc_over_mnesia(),
    halt(0).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

set_table() ->
    {atomic, ok} = mnesia:create_table(st, [{attributes,[k,v,x]},{record_name,rec},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(st, #rec{k=1,v=a,x=10}, write),
        mnesia:write(st, #rec{k=2,v=b,x=20}, write),
        mnesia:write(st, #rec{k=1,v=c,x=30}, write)
    end),
    p("set_read1", mnesia:transaction(fun() -> mnesia:read(st, 1) end)),
    p("set_matchobj", sort_atomic(mnesia:transaction(fun() ->
        mnesia:match_object(st, #rec{k='_',v='_',x='_'}, read) end))),
    p("set_allkeys", mnesia:transaction(fun() -> lists:sort(mnesia:all_keys(st)) end)).

bag_table() ->
    {atomic, ok} = mnesia:create_table(bt, [{attributes,[k,v,x]},{record_name,rec},{type,bag}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(bt, #rec{k=1,v=a,x=1}, write),
        mnesia:write(bt, #rec{k=1,v=b,x=2}, write),
        mnesia:write(bt, #rec{k=1,v=a,x=1}, write)
    end),
    p("bag_read1", mnesia:transaction(fun() -> lists:sort(mnesia:read(bt, 1)) end)),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:delete_object(bt, #rec{k=1,v=a,x=1}, write) end),
    p("bag_after_delobj", mnesia:transaction(fun() -> lists:sort(mnesia:read(bt, 1)) end)).

ordered_set_table() ->
    {atomic, ok} = mnesia:create_table(ot, [{attributes,[k,v,x]},{record_name,rec},{type,ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(K) -> mnesia:write(ot, #rec{k=K,v=K*10,x=0}, write) end, [5,1,3,2,4])
    end),
    p("oset_first", mnesia:transaction(fun() -> mnesia:first(ot) end)),
    p("oset_last", mnesia:transaction(fun() -> mnesia:last(ot) end)),
    p("oset_order", mnesia:transaction(fun() -> collect_keys(ot) end)).

collect_keys(Tab) -> collect_keys(Tab, mnesia:first(Tab), []).
collect_keys(_Tab, '$end_of_table', Acc) -> lists:reverse(Acc);
collect_keys(Tab, K, Acc) -> collect_keys(Tab, mnesia:next(Tab, K), [K|Acc]).

index_ops() ->
    {atomic, ok} = mnesia:create_table(it, [{attributes,[k,v,x]},{record_name,rec},{index,[v]}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(it, #rec{k=1,v=red,x=1}, write),
        mnesia:write(it, #rec{k=2,v=blue,x=2}, write),
        mnesia:write(it, #rec{k=3,v=red,x=3}, write)
    end),
    p("index_read_red", mnesia:transaction(fun() -> lists:sort(mnesia:index_read(it, red, v)) end)),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:delete(it, 1, write) end),
    p("index_after_delete", mnesia:transaction(fun() -> lists:sort(mnesia:index_read(it, red, v)) end)),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write(it, #rec{k=2,v=red,x=2}, write) end),
    p("index_after_change", mnesia:transaction(fun() -> lists:sort(mnesia:index_read(it, red, v)) end)),
    p("index_blue_empty", mnesia:transaction(fun() -> mnesia:index_read(it, blue, v) end)).

select_ops() ->
    {atomic, ok} = mnesia:create_table(mt, [{attributes,[k,v,x]},{record_name,rec}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(mt, #rec{k=1,v=#{tag => odd},x=10}, write),
        mnesia:write(mt, #rec{k=2,v=#{tag => even},x=20}, write),
        mnesia:write(mt, #rec{k=3,v=#{tag => odd},x=30}, write)
    end),
    %% map-pattern head: select records whose v map contains {tag => odd}
    MSmap = [{#rec{k='$1', v=#{tag => odd}, x='$2'}, [], [{{'$1','$2'}}]}],
    p("select_mapkey_odd", mnesia:transaction(fun() -> lists:sort(mnesia:select(mt, MSmap)) end)),
    %% guard-based select x > 15
    MSg = [{#rec{k='$1', v='_', x='$2'}, [{'>','$2',15}], ['$1']}],
    p("select_guard_x15", mnesia:transaction(fun() -> lists:sort(mnesia:select(mt, MSg)) end)).

select_cont_ordered() ->
    %% ordered_set select preserves key order across continuation batches.
    {atomic, ok} = mnesia:create_table(sc, [{attributes,[k,v,x]},{record_name,rec},{type,ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(K) -> mnesia:write(sc, #rec{k=K,v=K,x=K}, write) end, lists:seq(1,7))
    end),
    MS = [{#rec{k='$1', v='_', x='_'}, [], ['$1']}],
    R = mnesia:transaction(fun() ->
        {B1, C1} = mnesia:select(sc, MS, 3, read),
        drain(C1, [B1])
    end),
    p("select_cont_ordered", R).

drain('$end_of_table', Acc) -> lists:reverse(Acc);
drain(C, Acc) ->
    case mnesia:select(C) of
        {B, C2} -> drain(C2, [B|Acc]);
        '$end_of_table' -> lists:reverse(Acc)
    end.

transaction_abort() ->
    {atomic, ok} = mnesia:create_table(at, [{attributes,[k,v,x]},{record_name,rec}]),
    p("txn_abort", mnesia:transaction(fun() ->
        mnesia:write(at, #rec{k=1,v=a,x=1}, write),
        mnesia:abort(my_reason)
    end)),
    p("txn_abort_rollback", mnesia:transaction(fun() -> mnesia:read(at, 1) end)),
    %% reduce the exception abort to just its reason atom (stacktrace is
    %% module-name / file-path dependent and not portable across VMs).
    Exc = case mnesia:transaction(fun() -> error(boom) end) of
              {aborted, {Reason, _Stack}} -> Reason;
              Other -> Other
          end,
    p("txn_exception_reason", Exc).

nested_txn() ->
    {atomic, ok} = mnesia:create_table(nt, [{attributes,[k,v,x]},{record_name,rec}]),
    p("nested_result", mnesia:transaction(fun() ->
        mnesia:write(nt, #rec{k=1,v=outer,x=1}, write),
        Inner = mnesia:transaction(fun() ->
            mnesia:write(nt, #rec{k=2,v=inner,x=2}, write),
            inner_ok
        end),
        {nested, Inner}
    end)),
    p("nested_both", mnesia:transaction(fun() ->
        {mnesia:read(nt,1), mnesia:read(nt,2)} end)).

dirty_ops() ->
    {atomic, ok} = mnesia:create_table(dt, [{attributes,[k,v,x]},{record_name,rec},{index,[v]}]),
    ok = mnesia:dirty_write(dt, #rec{k=1,v=foo,x=1}),
    ok = mnesia:dirty_write(dt, #rec{k=2,v=bar,x=2}),
    p("dirty_read1", mnesia:dirty_read(dt, 1)),
    p("dirty_match", lists:sort(mnesia:dirty_match_object(dt, #rec{k='_',v='_',x='_'}))),
    p("dirty_index", lists:sort(mnesia:dirty_index_read(dt, foo, v))),
    MS = [{#rec{k='$1',v='_',x='_'}, [], ['$1']}],
    p("dirty_select", lists:sort(mnesia:dirty_select(dt, MS))),
    ok = mnesia:dirty_delete(dt, 1),
    p("dirty_after_del", mnesia:dirty_read(dt, 1)),
    p("dirty_first_is_2", mnesia:dirty_first(dt)).

counter_ops() ->
    {atomic, ok} = mnesia:create_table(ct, [{attributes,[k,v]},{type,set}]),
    V1 = mnesia:dirty_update_counter(ct, c, 5),
    V2 = mnesia:dirty_update_counter(ct, c, 3),
    V3 = mnesia:dirty_update_counter(ct, c, -2),
    p("counter_seq", [V1, V2, V3]),
    p("counter_read", mnesia:dirty_read(ct, c)),
    p("counter_fresh", mnesia:dirty_update_counter(ct, fresh, 10)).

iteration() ->
    {atomic, ok} = mnesia:create_table(wt, [{attributes,[k,v,x]},{record_name,rec},{type,ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(K) -> mnesia:write(wt, #rec{k=K,v=K,x=K}, write) end, [1,2,3])
    end),
    p("prev_of_3", mnesia:transaction(fun() -> mnesia:prev(wt, 3) end)),
    p("wread2", mnesia:transaction(fun() -> mnesia:wread({wt, 2}) end)).

fold_ops() ->
    {atomic, ok} = mnesia:create_table(ft, [{attributes,[k,v,x]},{record_name,rec},{type,ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(K) -> mnesia:write(ft, #rec{k=K,v=K,x=K*100}, write) end, [1,2,3,4])
    end),
    p("foldl_sum", mnesia:transaction(fun() ->
        mnesia:foldl(fun(#rec{x=X}, Acc) -> Acc + X end, 0, ft) end)),
    p("foldl_order", mnesia:transaction(fun() ->
        lists:reverse(mnesia:foldl(fun(#rec{k=K}, Acc) -> [K|Acc] end, [], ft)) end)),
    p("foldr_order", mnesia:transaction(fun() ->
        lists:reverse(mnesia:foldr(fun(#rec{k=K}, Acc) -> [K|Acc] end, [], ft)) end)).

table_info_shapes() ->
    {atomic, ok} = mnesia:create_table(ti, [{attributes,[k,v,x]},{record_name,rec},{type,bag}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(ti, #rec{k=1,v=a,x=1}, write),
        mnesia:write(ti, #rec{k=1,v=b,x=2}, write),
        mnesia:write(ti, #rec{k=2,v=c,x=3}, write)
    end),
    p("ti_type", mnesia:table_info(ti, type)),
    p("ti_size", mnesia:table_info(ti, size)),
    p("ti_attrs", mnesia:table_info(ti, attributes)),
    p("ti_arity", mnesia:table_info(ti, arity)),
    p("ti_recname", mnesia:table_info(ti, record_name)),
    p("ti_storage", mnesia:table_info(ti, storage_type)),
    p("ti_w2r_isnode", mnesia:table_info(ti, where_to_read) =:= node()).

table_mgmt() ->
    %% clear_table
    {atomic, ok} = mnesia:create_table(cl, [{attributes,[k,v]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({cl,1,a}), mnesia:write({cl,2,b}) end),
    Before = mnesia:table_info(cl, size),
    {atomic, ok} = mnesia:clear_table(cl),
    p("clear_table", {Before, mnesia:table_info(cl, size)}),
    %% add_table_index / del_table_index -- the transient-index ets:delete/1 path
    {atomic, ok} = mnesia:create_table(ai, [{attributes,[k,v,x]},{record_name,rec}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(ai, #rec{k=1,v=p,x=1}, write),
        mnesia:write(ai, #rec{k=2,v=p,x=2}, write)
    end),
    R1 = mnesia:add_table_index(ai, v),
    Read = mnesia:transaction(fun() -> lists:sort(mnesia:index_read(ai, p, v)) end),
    R2 = mnesia:del_table_index(ai, v),
    p("add_del_index", {R1, Read, R2}),
    %% delete_table
    {atomic, ok} = mnesia:create_table(dl, [{attributes,[k,v]}]),
    In1 = lists:member(dl, mnesia:system_info(tables)),
    {atomic, ok} = mnesia:delete_table(dl),
    p("delete_table", {In1, lists:member(dl, mnesia:system_info(tables))}).

transform_table() ->
    {atomic, ok} = mnesia:create_table(tt, [{attributes,[k,v]},{type,set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write({tt, 1, hello}), mnesia:write({tt, 2, world}) end),
    Res = mnesia:transform_table(tt, fun({tt, K, V}) -> {tt, K, V, 0} end, [k, v, z]),
    p("transform_res", Res),
    p("transform_attrs", mnesia:table_info(tt, attributes)),
    p("transform_read1", mnesia:transaction(fun() -> mnesia:read(tt, 1) end)).

activity_ctx() ->
    {atomic, ok} = mnesia:create_table(av, [{attributes,[k,v]},{type,set}]),
    p("activity_txn", mnesia:activity(transaction,
        fun() -> mnesia:write({av, 1, x}), mnesia:read({av, 1}) end)),
    p("activity_async_dirty", mnesia:activity(async_dirty,
        fun() -> mnesia:read({av, 1}) end)),
    mnesia:dirty_write({av, 2, y}),
    p("activity_ets", mnesia:activity(ets, fun() -> mnesia:read({av, 2}) end)),
    p("sync_txn", mnesia:sync_transaction(fun() -> mnesia:write({av, 3, z}), done end)),
    p("activity4", mnesia:activity(transaction,
        fun(N) -> mnesia:write({av, N, val}), mnesia:read({av, N}) end, [99], mnesia)).

qlc_over_mnesia() ->
    {atomic, ok} = mnesia:create_table(ql, [{attributes,[k,v,x]},{record_name,rec},{type,ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(K) -> mnesia:write(ql, #rec{k=K,v=K*2,x=0}, write) end, [1,2,3,4])
    end),
    Q = fun() ->
        H = qlc:q([{K,V} || #rec{k=K, v=V} <- mnesia:table(ql), V > 4]),
        lists:sort(qlc:e(H))
    end,
    p("qlc", mnesia:transaction(Q)).

sort_atomic({atomic, L}) when is_list(L) -> {atomic, lists:sort(L)};
sort_atomic(Other) -> Other.
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-mnesia-adv-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, DRIVER).expect("write driver escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat driver").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod driver");
    }
    p
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand)
/// and return the `tag|term` result lines, in driver order. The escript
/// compiler emits `%`-prefixed warnings (e.g. for the intentional `error(boom)`
/// or the catch); a result line is exactly `<tag>|<term>`, so keep only lines
/// whose first `|`-delimited field is a non-empty lowercase tag.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn mnesia-advanced driver");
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

/// Every advanced mnesia operation in the driver produces a byte-identical
/// result on DREAM (`dream escript` -- real `mnesia.beam` over DREAM's ETS +
/// select/match-spec machinery) and OTP 29.0.1 (`escript`). OTP runs live as a
/// sanity gate; a baseline drift fails loudly rather than silently re-pinning.
///
/// This is the regression lock for the `ets:delete/1` write-access fix (the
/// `add_del_index` probe is the one that crashed before the fix) and the proof
/// that the recent ETS match-spec map-pattern support carries through mnesia
/// selects (`select_mapkey_odd`).
#[test]
fn dream_mnesia_advanced_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_mnesia_advanced_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_driver();

    // Sanity gate: OTP 29.0.1 must run the whole driver and emit a non-trivial
    // set of result lines. An empty result means the driver itself broke.
    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 40,
        "sanity: OTP 29.0.1 mnesia driver emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM mnesia advanced-op result diverged from OTP 29.0.1 \
         (a divergence routes into the DREAM ETS / BIF / interp layer, never mnesia.beam)"
    );
}
