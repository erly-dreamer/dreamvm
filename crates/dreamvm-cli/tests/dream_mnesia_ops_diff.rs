//! Differential sweep of mnesia OPS not covered by the existing
//! `dream_mnesia_advanced_diff` / `dream_mnesia_deep_diff` /
//! `dream_mnesia_frag_diff` suites.
//!
//! ## What this covers
//!
//! - **QLC multi-table cross-join** -- `qlc:q` with two `mnesia:table/1`
//!   references (inner-loop join); the join result must be byte-identical.
//! - **QLC traversal options** -- `mnesia:table/2` with
//!   `{traverse, {select, MS}}` and `qlc:sort/1`.
//! - **QLC count / bag** -- `length(qlc:e(H))` with a guard, `qlc:e` over a
//!   bag table.
//! - **Lock modes on write/3** -- `mnesia:write/3` with `write`, `sticky_write`
//!   and `read` (the last must return `{aborted, {bad_type, Tab, read}}`).
//! - **Error shapes** -- exact `{aborted, Reason}` shapes for common misuse:
//!   `no_exists`, `bad_type`, `already_exists`, index_read without an index,
//!   `table_info/2` on a non-existent table (exits with 3-element no_exists).
//! - **system_info keys** -- `version`, `schema_location`, `is_running`,
//!   `db_nodes`, `running_db_nodes`, `tables`.
//! - **Deep table_info keys** -- `memory`, `active_replicas`, `load_node`,
//!   `load_reason`, `where_to_read`, `where_to_write`.
//! - **Subscription event shapes** -- `simple` subscribe write / delete /
//!   delete_object events; `detailed` subscribe capturing `OldRecords` and
//!   old-vs-new record delivery for successive writes to the same key.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly rather than silently re-pinning); DREAM
//! is then asserted to emit identical lines. Process-specific or timing-sensitive
//! values (pids, version strings, table memory word counts) are normalised inside
//! the probe before printing so the output is deterministic and portable.

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// The driver module source. This is compiled ONCE with the pinned OTP `erlc`
/// (which runs the qlc parse transform at compile time) into a `.beam` that
/// both OTP and DREAM then execute. Pre-compiling sidesteps DREAM's source-mode
/// qlc parse-transform compile cost (a documented substrate perf item, same
/// approach as `dream_qlc_engine_diff`) so the differential isolates the mnesia
/// engine, not the source-compile latency.
const DRIVER_SRC: &str = r#"-module(mnesia_ops_driver).
-export([main/0]).
-include_lib("stdlib/include/qlc.hrl").

main() ->
    ok = mnesia:start(),
    qlc_cross_join(),
    qlc_traversal_opts(),
    qlc_count_and_bag(),
    lock_modes(),
    error_shapes(),
    system_info_keys(),
    deep_table_info(),
    subscribe_events(),
    halt(0).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

qlc_cross_join() ->
    {atomic, ok} = mnesia:create_table(qc1, [{attributes, [k, v]}, {type, set}]),
    {atomic, ok} = mnesia:create_table(qc2, [{attributes, [k, v]}, {type, set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write({qc1, 1, 10}), mnesia:write({qc1, 2, 20}), mnesia:write({qc1, 3, 30})
    end),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write({qc2, a, 10}), mnesia:write({qc2, b, 20}), mnesia:write({qc2, c, 99})
    end),
    p("qlc_cross", mnesia:transaction(fun() ->
        H = qlc:q([{K1, K2} || {qc1, K1, V1} <- mnesia:table(qc1),
                                 {qc2, K2, V2} <- mnesia:table(qc2),
                                 V1 =:= V2]),
        lists:sort(qlc:e(H))
    end)).

qlc_traversal_opts() ->
    {atomic, ok} = mnesia:create_table(qt, [{attributes, [k, v, x]}, {type, ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(I) -> mnesia:write({qt, I, I * 2, I * I}) end, lists:seq(1, 10))
    end),
    p("qlc_filter", mnesia:transaction(fun() ->
        H = qlc:q([{K, V} || {qt, K, V, _X} <- mnesia:table(qt), V > 10]),
        qlc:e(H)
    end)),
    p("qlc_sort", mnesia:transaction(fun() ->
        H = qlc:q([K || {qt, K, V, _X} <- mnesia:table(qt), V < 10]),
        qlc:e(qlc:sort(H))
    end)),
    p("qlc_table_ms", mnesia:transaction(fun() ->
        MS = [{{'qt', '$1', '$2', '_'}, [{'<', '$1', 4}], [{{'$1', '$2'}}]}],
        H = qlc:q([R || R <- mnesia:table(qt, [{traverse, {select, MS}}])]),
        qlc:e(H)
    end)).

qlc_count_and_bag() ->
    p("qlc_count", mnesia:transaction(fun() ->
        H = qlc:q([1 || {qt, _, V, _} <- mnesia:table(qt), V rem 2 =:= 0]),
        length(qlc:e(H))
    end)),
    {atomic, ok} = mnesia:create_table(qb, [{attributes, [k, v]}, {type, bag}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write({qb, 1, a}), mnesia:write({qb, 1, b}),
        mnesia:write({qb, 2, a}), mnesia:write({qb, 2, c})
    end),
    p("qlc_bag", mnesia:transaction(fun() ->
        H = qlc:q([V || {qb, _, V} <- mnesia:table(qb)]),
        lists:sort(qlc:e(H))
    end)).

lock_modes() ->
    {atomic, ok} = mnesia:create_table(lm, [{attributes, [k, v]}, {type, set}]),
    p("lock_write", mnesia:transaction(fun() ->
        mnesia:write(lm, {lm, 1, hello}, write)
    end)),
    p("lock_sticky", mnesia:transaction(fun() ->
        mnesia:write(lm, {lm, 2, world}, sticky_write)
    end)),
    p("lock_read_raises", mnesia:transaction(fun() ->
        mnesia:write(lm, {lm, 3, bad}, read)
    end)),
    p("lock_reads", mnesia:transaction(fun() ->
        lists:sort(mnesia:match_object(lm, {lm, '_', '_'}, read))
    end)).

error_shapes() ->
    {atomic, ok} = mnesia:create_table(es, [{attributes, [k, v]}, {type, set}]),
    p("no_exists_read", mnesia:transaction(fun() ->
        mnesia:read(does_not_exist, key)
    end)),
    p("bad_arity_write", mnesia:transaction(fun() ->
        mnesia:write({es, 1, 2, too_many_fields})
    end)),
    p("dup_create", mnesia:create_table(es, [{attributes, [k, v]}])),
    p("del_nonexistent", mnesia:delete_table(no_such_table_xyz)),
    p("clear_nonexistent", mnesia:clear_table(no_such_table_xyz)),
    p("ti_nonexistent", try
        mnesia:table_info(no_such_table_xyz, type)
    catch
        exit:{aborted, {no_exists, no_such_table_xyz, type}} ->
            {no_exists, no_such_table_xyz, type}
    end),
    p("index_no_index", element(1, mnesia:transaction(fun() ->
        mnesia:index_read(es, val, v)
    end))).

system_info_keys() ->
    p("sysinfo_version_is_list", is_list(mnesia:system_info(version))),
    p("sysinfo_schema_location", mnesia:system_info(schema_location)),
    p("sysinfo_is_running", mnesia:system_info(is_running)),
    p("sysinfo_db_nodes_len", length(mnesia:system_info(db_nodes))),
    p("sysinfo_running_db_len", length(mnesia:system_info(running_db_nodes))),
    p("sysinfo_has_schema", lists:member(schema, mnesia:system_info(tables))).

deep_table_info() ->
    {atomic, ok} = mnesia:create_table(dti, [{attributes, [k, v]}, {type, set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(I) -> mnesia:write({dti, I, I * 10}) end, lists:seq(1, 5))
    end),
    p("ti_memory_is_int", is_integer(mnesia:table_info(dti, memory))),
    Reps = mnesia:table_info(dti, active_replicas),
    p("ti_active_reps_len", length(Reps)),
    p("ti_active_reps_has_node", lists:member(node(), Reps)),
    p("ti_load_node_is_node", mnesia:table_info(dti, load_node) =:= node()),
    p("ti_load_reason", mnesia:table_info(dti, load_reason)),
    p("ti_where_to_read", mnesia:table_info(dti, where_to_read) =:= node()),
    p("ti_where_to_write_has_node",
      lists:member(node(), mnesia:table_info(dti, where_to_write))).

subscribe_events() ->
    {atomic, ok} = mnesia:create_table(sub, [{attributes, [k, v]}, {type, set}]),
    {ok, _} = mnesia:subscribe({table, sub, simple}),

    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({sub, 1, alpha}) end),
    receive
        {mnesia_table_event, {write, {sub, 1, alpha}, _}} ->
            p("sub_write_simple", ok)
    after 2000 -> p("sub_write_simple", timeout)
    end,

    {atomic, ok} = mnesia:transaction(fun() -> mnesia:delete({sub, 1}) end),
    receive
        {mnesia_table_event, {delete, {sub, 1}, _}} ->
            p("sub_delete_simple", ok)
    after 2000 -> p("sub_delete_simple", timeout)
    end,

    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({sub, 2, beta}) end),
    receive {mnesia_table_event, _} -> ok after 2000 -> ok end,
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:delete_object({sub, 2, beta}) end),
    receive
        {mnesia_table_event, {delete_object, {sub, 2, beta}, _}} ->
            p("sub_delete_obj_simple", ok)
    after 2000 -> p("sub_delete_obj_simple", timeout)
    end,

    {ok, _} = mnesia:unsubscribe({table, sub, simple}),
    {ok, _} = mnesia:subscribe({table, sub, detailed}),

    %% detailed event format: {write, Tab, NewRecord, OldRecords, TransId}
    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({sub, 3, gamma}) end),
    receive
        {mnesia_table_event, {write, sub, {sub, 3, gamma}, [], _}} ->
            p("sub_detailed_write_new", ok)
    after 2000 -> p("sub_detailed_write_new", timeout)
    end,

    {atomic, ok} = mnesia:transaction(fun() -> mnesia:write({sub, 3, delta}) end),
    receive
        {mnesia_table_event, {write, sub, {sub, 3, delta}, [{sub, 3, gamma}], _}} ->
            p("sub_detailed_write_update", ok)
    after 2000 -> p("sub_detailed_write_update", timeout)
    end,

    {ok, _} = mnesia:unsubscribe({table, sub, detailed}).

"#;

fn make_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-mnesia-ops-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("mkdir driver dir");
    p
}

/// Compile `mnesia_ops_driver.erl` with the pinned OTP `erlc` (the qlc parse
/// transform runs here, once) into `dir`, returning the module name.
fn otp_compile_driver(otp_root: &Path, dir: &Path) -> &'static str {
    let erl = dir.join("mnesia_ops_driver.erl");
    std::fs::write(&erl, DRIVER_SRC).expect("write driver .erl");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn OTP erlc");
    assert!(
        status.success(),
        "OTP erlc failed on mnesia_ops_driver.erl"
    );
    "mnesia_ops_driver"
}

/// A one-line escript runner that adds `dir` to the code path and calls
/// `mnesia_ops_driver:main/0`. Both VMs run this same runner over the same
/// `erlc`-produced `.beam`, so the only variable is the VM executing the
/// already-parse-transformed bytecode.
fn write_runner(dir: &Path) -> PathBuf {
    let runner = dir.join("run_mnesia_ops_driver.escript");
    let src = format!(
        "#!/usr/bin/env escript\n\
         %%! -mnesia schema_location ram -noshell\n\
         main(_) ->\n\
         \x20   code:add_path(\"{}\"),\n\
         \x20   application:set_env(mnesia, schema_location, ram),\n\
         \x20   mnesia_ops_driver:main(),\n\
         \x20   halt(0).\n",
        dir.display()
    );
    std::fs::write(&runner, src).expect("write runner escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&runner)
            .expect("stat runner")
            .permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&runner, perm).expect("chmod runner");
    }
    runner
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn mnesia-ops driver");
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

/// Every probe produces a byte-identical result on DREAM (`dream escript` --
/// real `mnesia.beam` over DREAM's ETS + BIF layer) and OTP 29.0.1 (`escript`).
/// OTP runs live as a sanity gate; a baseline drift fails loudly rather than
/// silently re-pinning.
///
/// Key correctness probes:
/// - `qlc_cross`: two-table inner join via `mnesia:table/1` gives the same
///   records (and same sorted order) on both VMs.
/// - `lock_read_raises`: `mnesia:write/3` with a `read` lock correctly returns
///   `{aborted, {bad_type, Tab, read}}`.
/// - `no_exists_read` / `bad_arity_write` / `dup_create`: error shapes match
///   OTP exactly -- not approximately.
/// - `ti_nonexistent`: `table_info/2` on a missing table exits with
///   `{no_exists, Tab, Key}` (3-element), not the 2-element form.
/// - `sub_detailed_write_update`: second write to the same key delivers the
///   previous record in the `OldRecords` field of the detailed event.
///
/// All probe values that carry process-specific or host-specific data (node
/// name, version string, memory word count) are normalised inside the driver
/// to boolean or length before printing, so the diff is stable across hosts.
#[test]
fn dream_mnesia_ops_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_mnesia_ops_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = make_tmpdir("driver");
    otp_compile_driver(&otp_root, &dir);
    let script = write_runner(&dir);

    // Sanity gate: OTP 29.0.1 must run the whole driver and emit a non-trivial
    // set of result lines. An empty result means the driver itself broke.
    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 30,
        "sanity: OTP 29.0.1 mnesia-ops driver emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM mnesia-ops result diverged from OTP 29.0.1 \
         (a divergence routes into the DREAM ETS / BIF / interp layer, never mnesia.beam)"
    );
}
