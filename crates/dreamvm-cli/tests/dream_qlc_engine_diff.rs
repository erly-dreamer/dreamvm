//! Differential coverage for OTP's `qlc` query engine.
//!
//! The fixture is compiled with the pinned OTP `erlc`, including the
//! `qlc.hrl` parse transform, then the same `.beam` runs on OTP and DREAM. This
//! checks DREAM's loader, interpreter, and ETS, DETS, Mnesia, match-spec, and
//! list behavior without mixing source-compilation performance into the result.
//!
//! The battery covers list and table generators, filters, nested and merge
//! joins, sorting, folds, cursors, query plans, `string_to_handle`, cache and
//! uniqueness options, and disk-spill sorting. Results are reduced to stable
//! `tag|term` lines: unordered collections are sorted, exceptions are reduced
//! to reasons, and VM-specific fun, pid, and reference identities are omitted.
//!
//! A smaller escript case separately checks source compilation through DREAM.
//! Larger qlc parse transforms are still slow under the interpreter; that is a
//! compilation-performance issue rather than part of this runtime differential.

mod support;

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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The qlc-engine driver module. `qlc:q/1` uses the `qlc.hrl` parse transform,
/// applied once when this module is compiled with `erlc` -- the same path a
/// real OTP application ships. `main/1` prints exactly one `<tag>|<term>` line
/// per probe; the harness compares DREAM's lines to OTP's. Every generator
/// order that is not guaranteed (ETS / dets `set` traversal, join output) is
/// `lists:sort`ed in the probe so no hash-bucket artifact leaks in; cursors
/// over lists keep their (deterministic) order.
const DRIVER: &str = r#"-module(qlc_engine_battery).
-include_lib("stdlib/include/qlc.hrl").
-export([main/1]).
-record(emp, {id, dept, name}).
-record(dept, {id, dname}).

main(WorkDir) ->
    application:set_env(mnesia, schema_location, ram),
    ok = mnesia:start(),
    list_gen(),
    list_filter_guard(),
    filter_error_skip(),
    multi_gen(),
    nested_loop_join(),
    join_dup_keys(),
    three_way_join(),
    join_merge(),
    sort_ops(),
    sort_order_fun(),
    sort_disk_merge(WorkDir),
    keysort_ops(),
    fold_ops(),
    cursor_paging(),
    cursor_boundary(),
    cursor_cross_process(),
    append_ops(),
    eval_op(),
    unique_cache_opts(),
    string_to_handle_ops(),
    ets_gen(),
    ets_traverse_select(),
    ets_traverse_select_ms(),
    ets_lookup_join(),
    ets_constrained_key(),
    info_ops(),
    dets_gen(WorkDir),
    dets_traverse_select(WorkDir),
    mnesia_gen(),
    mnesia_join(),
    ok.

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

list_gen() ->
    L = [{N, N*N} || N <- lists:seq(1,10)],
    H = qlc:q([{A,B} || {A,B} <- L, B > 20]),
    p("list_gen", qlc:e(H)).

list_filter_guard() ->
    H = qlc:q([X || X <- lists:seq(1,20), X rem 3 =:= 0]),
    p("list_filter", qlc:e(H)).

%% qlc treats a filter that raises as `false` (the element is skipped), it does
%% NOT crash the whole query. Here `10 div 0` errors for X=0, which is skipped.
filter_error_skip() ->
    H = qlc:q([X || X <- [1,2,0,4], 10 div X > 0]),
    p("filter_error_skip", qlc:e(H)).

multi_gen() ->
    H = qlc:q([{X,Y} || X <- [1,2,3], Y <- [1,2,3], X < Y]),
    p("multi_gen", lists:sort(qlc:e(H))).

nested_loop_join() ->
    A = [{1,a},{2,b},{3,c}],
    B = [{1,x},{2,y},{2,z},{4,w}],
    H = qlc:q([{K,V1,V2} || {K,V1} <- A, {K2,V2} <- B, K =:= K2]),
    p("nested_join", lists:sort(qlc:e(H))).

join_dup_keys() ->
    A = [{1,a},{1,b},{2,c}],
    B = [{1,x},{1,y},{2,z}],
    H = qlc:q([{K,Va,Vb} || {K,Va} <- A, {K2,Vb} <- B, K =:= K2]),
    p("join_dup", lists:sort(qlc:e(H))).

three_way_join() ->
    A = [{1,a},{2,b}],
    B = [{1,x},{2,y}],
    C = [{1,p},{2,q}],
    H = qlc:q([{K,Va,Vb,Vc} ||
                  {K,Va} <- A, {K2,Vb} <- B, {K3,Vc} <- C,
                  K =:= K2, K2 =:= K3]),
    p("three_join", lists:sort(qlc:e(H))).

join_merge() ->
    A = [{1,a},{2,b},{3,c},{4,d}],
    B = [{2,x},{3,y},{5,z}],
    H = qlc:q([{K,Va,Vb} || {K,Va} <- A, {K2,Vb} <- B, K =:= K2],
              [{join, merge}]),
    p("join_merge", lists:sort(qlc:e(H))).

sort_ops() ->
    L = [{3,c},{1,a},{2,b},{1,d}],
    H = qlc:q([X || X <- L]),
    p("sort_asc", qlc:e(qlc:sort(H))),
    p("sort_desc", qlc:e(qlc:sort(H, [{order, descending}]))),
    p("sort_unique", qlc:e(qlc:sort(qlc:q([X || X <- [3,1,2,3,1,2]]), [{unique, true}]))).

%% Custom comparator via {order, Fun}: Fun(A,B) returns true when A should sort
%% before B. Here `>=` produces a descending order, exercising the user-supplied
%% comparator path (distinct from the ascending/descending atom orders above).
sort_order_fun() ->
    H = qlc:q([X || X <- [5,3,8,1,9,2,7]]),
    p("sort_order_fun_desc", qlc:e(qlc:sort(H, [{order, fun(A,B) -> A >= B end}]))).

%% The disk-merge sort path: `{size, 1}` forces qlc:sort to spill to a temp file
%% (the merge-sort-on-disk branch) instead of sorting in memory, and `{compressed,
%% true}` exercises the compressed temp-file variant. Both must produce the same
%% fully-ordered result as the in-memory sort. The input is a deterministic
%% shuffle of 1..200 so the answer is exactly lists:seq(1,200); we assert the
%% boolean to keep the line node-independent and short.
sort_disk_merge(WorkDir) ->
    Shuf = [X || {_, X} <- lists:sort([{erlang:phash2(N, 1000), N} || N <- lists:seq(1, 200)])],
    H = qlc:q([X || X <- Shuf]),
    Expected = lists:seq(1, 200),
    p("sort_disk_size1", qlc:e(qlc:sort(H, [{size, 1}, {tmpdir, WorkDir}])) =:= Expected),
    p("sort_disk_compressed",
      qlc:e(qlc:sort(H, [{size, 1}, {compressed, true}, {tmpdir, WorkDir}])) =:= Expected).

keysort_ops() ->
    L = [{3,a,z},{1,b,y},{2,c,x},{1,d,w}],
    H = qlc:q([X || X <- L]),
    p("keysort1", qlc:e(qlc:keysort(1, H))),
    p("keysort3", qlc:e(qlc:keysort(3, H))),
    p("keysort1_desc", qlc:e(qlc:keysort(1, H, [{order, descending}]))),
    %% keysort is stable: equal keys keep input order
    HS = qlc:q([X || X <- [{1,a},{1,b},{1,c},{2,d}]]),
    p("keysort_stable", qlc:e(qlc:keysort(1, HS))).

fold_ops() ->
    H = qlc:q([X || X <- lists:seq(1,10), X rem 2 =:= 0]),
    p("fold3_sum", qlc:fold(fun(X,A) -> X + A end, 0, H)),
    H2 = qlc:q([X || X <- [5,2,8,1,9,3]]),
    p("fold4_acc", qlc:fold(fun(X,A) -> [X|A] end, [], H2, [])).

cursor_paging() ->
    H = qlc:q([X*X || X <- lists:seq(1,10)]),
    C = qlc:cursor(H),
    B1 = qlc:next_answers(C, 3),
    B2 = qlc:next_answers(C, 3),
    Rest = qlc:next_answers(C, all_remaining),
    ok = qlc:delete_cursor(C),
    p("cursor_b1", B1),
    p("cursor_b2", B2),
    p("cursor_rest", Rest).

cursor_boundary() ->
    H = qlc:q([X || X <- [1,2,3,4,5,6]]),
    C = qlc:cursor(H),
    A = qlc:next_answers(C, 3),
    B = qlc:next_answers(C, 3),
    D = qlc:next_answers(C, 3),
    qlc:delete_cursor(C),
    p("cb_a", A), p("cb_b", B), p("cb_empty_tail", D),
    %% overshoot: ask for more than remain
    H2 = qlc:q([X || X <- [1,2,3]]),
    C2 = qlc:cursor(H2),
    Over = qlc:next_answers(C2, 10),
    qlc:delete_cursor(C2),
    p("cb_overshoot", Over).

cursor_cross_process() ->
    H = qlc:q([X*X || X <- lists:seq(1,8)]),
    Parent = self(),
    spawn(fun() ->
        C = qlc:cursor(H, []),
        B = qlc:next_answers(C, 4),
        qlc:delete_cursor(C),
        Parent ! {result, B}
    end),
    receive {result, B} -> p("cursor_xproc", B)
    after 5000 -> p("cursor_xproc", timeout) end.

append_ops() ->
    H1 = qlc:q([X || X <- [1,2,3]]),
    H2 = qlc:q([X || X <- [4,5,6]]),
    p("append2", qlc:e(qlc:append(H1, H2))),
    p("append_list", qlc:e(qlc:append([[1,2],[3,4],[5]]))).

eval_op() ->
    H = qlc:q([B || {_,B} <- [{N, N*2} || N <- lists:seq(1,5)]]),
    p("eval", qlc:eval(H)).

unique_cache_opts() ->
    p("unique", qlc:e(qlc:q([X || X <- [1,2,2,3,3,3,4]], [{unique, true}]))),
    p("cache", qlc:e(qlc:q([X*2 || X <- [1,2,3,2,1]], [{cache, true}]))),
    p("cache_list", qlc:e(qlc:q([X || X <- [1,2,3]], [{cache, list}]))).

string_to_handle_ops() ->
    H1 = qlc:string_to_handle("[X || X <- [1,2,3,4], X > 2]."),
    p("sth1", qlc:e(H1)),
    H2 = qlc:string_to_handle("[X || X <- [5,3,1,4,2]].", [{unique, true}]),
    p("sth2_opts", qlc:e(H2)),
    Bs = erl_eval:add_binding('T', 5, erl_eval:new_bindings()),
    H3 = qlc:string_to_handle("[X || X <- lists:seq(1,10), X > T].", [{unique, true}], Bs),
    p("sth3_bind", qlc:e(H3)),
    p("sth_bad", element(1, qlc:string_to_handle("not valid [["))).

ets_gen() ->
    T = ets:new(et, [set]),
    [ets:insert(T, {N, N*10}) || N <- lists:seq(1,8)],
    H = qlc:q([{K,V} || {K,V} <- ets:table(T), V > 30]),
    p("ets_gen", lists:sort(qlc:e(H))),
    ets:delete(T).

ets_traverse_select() ->
    T = ets:new(et, [set]),
    [ets:insert(T, {N, N*3}) || N <- lists:seq(1,6)],
    H = qlc:q([{K,V} || {K,V} <- ets:table(T, [{traverse, select}]), V > 9]),
    p("ets_traverse", lists:sort(qlc:e(H))),
    ets:delete(T).

ets_traverse_select_ms() ->
    T = ets:new(et, [ordered_set]),
    [ets:insert(T, {N, N*2}) || N <- lists:seq(1,6)],
    H = qlc:q([{K,V} || {K,V} <-
                  ets:table(T, [{traverse, {select, [{'$1',[],['$1']}]}}])]),
    p("ets_traverse_ms", lists:sort(qlc:e(H))),
    ets:delete(T).

%% lookup join: two ETS tables joined on key -> the inner generator is rewritten
%% into a key lookup. Verify the ANSWERS are correct (the plan text is checked
%% separately in info_ops).
ets_lookup_join() ->
    T1 = ets:new(t1, [set]),
    T2 = ets:new(t2, [set]),
    [ets:insert(T1, {N, {left, N}}) || N <- lists:seq(1,10)],
    [ets:insert(T2, {N, {right, N*N}}) || N <- [2,4,6,8]],
    H = qlc:q([{K, L, R} ||
                  {K, L} <- ets:table(T1),
                  {K2, R} <- ets:table(T2),
                  K =:= K2]),
    p("ets_lookup_join", lists:sort(qlc:e(H))),
    ets:delete(T1), ets:delete(T2).

%% ETS key constrained to constants -> qlc uses ets:lookup, not full traversal.
ets_constrained_key() ->
    T = ets:new(t, [set]),
    [ets:insert(T, {N, N*7}) || N <- lists:seq(1,50)],
    p("ets_const_key", qlc:e(qlc:q([V || {K,V} <- ets:table(T), K =:= 4]))),
    p("ets_or_key", lists:sort(qlc:e(
        qlc:q([V || {K,V} <- ets:table(T), K =:= 3 orelse K =:= 9])))),
    ets:delete(T).

info_ops() ->
    %% answers are correct regardless of plan text
    H = qlc:q([{K,V} || {K,V} <- [{1,a},{2,b}]]),
    p("info_answers", qlc:e(H)),
    %% info on a flat plan is a non-empty string
    p("info_is_string", is_list(qlc:info(H)) andalso length(qlc:info(H)) > 0),
    %% abstract_code format yields a term, not a string
    HA = qlc:q([X+1 || X <- [1,2,3], X > 1]),
    p("info_abstract_tuple", is_tuple(qlc:info(HA, [{format, abstract_code}]))),
    %% the lookup-join / constrained-key rewrite is reflected in the plan text
    T = ets:new(t, [set]),
    [ets:insert(T, {N, N}) || N <- lists:seq(1,5)],
    HL = qlc:q([V || {K,V} <- ets:table(T), K =:= 3]),
    p("info_has_lookup", string:find(qlc:info(HL), "lookup") =/= nomatch),
    ets:delete(T),
    %% exact simple plan text (printable-integer list renders as a string)
    HS = qlc:q([X || X <- [1,2,3]]),
    p("info_exact", lists:flatten(qlc:info(HS))),
    %% {format, string} renders the optimized plan as an Erlang-source string;
    %% the ets:match_spec_run/ets:match_spec_compile rewrite over a printable
    %% list must be byte-identical to OTP. This is the highest-yield exactness
    %% spot for qlc:info: the entire compiled match-spec is reproduced as text.
    HF = qlc:q([X || X <- [1,2,3,4,5], X > 2]),
    p("info_format_string", lists:flatten(qlc:info(HF, [{format, string}]))).

dets_gen(WorkDir) ->
    F = filename:join(WorkDir, "generator.dets"),
    file:delete(F),
    {ok, D} = dets:open_file(qdg, [{file, F}, {type, set}]),
    [dets:insert(D, {N, N+1000}) || N <- lists:seq(1,6)],
    H = qlc:q([{K,V} || {K,V} <- dets:table(D), K > 3]),
    p("dets_gen", lists:sort(qlc:e(H))),
    dets:close(D),
    file:delete(F).

dets_traverse_select(WorkDir) ->
    F = filename:join(WorkDir, "traverse-select.dets"),
    file:delete(F),
    {ok, D} = dets:open_file(qds, [{file, F}, {type, set}]),
    [dets:insert(D, {N, N*3}) || N <- lists:seq(1,10)],
    H = qlc:q([{K,V} || {K,V} <- dets:table(D, [{traverse, select}]), V > 15]),
    p("dets_traverse", lists:sort(qlc:e(H))),
    dets:close(D),
    file:delete(F).

mnesia_gen() ->
    {atomic, ok} = mnesia:create_table(mg, [{attributes, [k, v]}, {type, ordered_set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        lists:foreach(fun(K) -> mnesia:write({mg, K, K*2}) end, [1,2,3,4]) end),
    R = mnesia:transaction(fun() ->
        H = qlc:q([{K,V} || {mg,K,V} <- mnesia:table(mg), V > 4]),
        lists:sort(qlc:e(H))
    end),
    p("mnesia_gen", R).

mnesia_join() ->
    {atomic, ok} = mnesia:create_table(emp, [{attributes, record_info(fields, emp)}, {type, set}]),
    {atomic, ok} = mnesia:create_table(dept, [{attributes, record_info(fields, dept)}, {type, set}]),
    {atomic, ok} = mnesia:transaction(fun() ->
        mnesia:write(#emp{id=1, dept=10, name=alice}),
        mnesia:write(#emp{id=2, dept=20, name=bob}),
        mnesia:write(#emp{id=3, dept=10, name=carol}),
        mnesia:write(#dept{id=10, dname=eng}),
        mnesia:write(#dept{id=20, dname=sales})
    end),
    R = mnesia:transaction(fun() ->
        H = qlc:q([{N, DN} ||
                      #emp{dept=D, name=N} <- mnesia:table(emp),
                      #dept{id=DID, dname=DN} <- mnesia:table(dept),
                      D =:= DID]),
        lists:sort(qlc:e(H))
    end),
    p("mnesia_join", R).
"#;

/// A tiny `dreamvm escript` source-compile smoke probe: a single parse-transformed
/// `qlc:q` in escript source mode. This proves DREAM still *compiles + loads*
/// the qlc parse transform through the escript source path (modest queries
/// compile fine; only multi-join modules hit the documented compile-time perf
/// cliff, which is a substrate issue, not a qlc-engine bug).
const SMOKE_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! -noshell
-include_lib("stdlib/include/qlc.hrl").
main(_) ->
    H = qlc:q([{A,B} || {A,B} <- [{1,a},{2,b},{3,c}], A > 1]),
    io:format("smoke|~0p~n", [qlc:e(H)]),
    halt(0).
"#;

/// Compile `qlc_engine_battery.erl` with the pinned OTP `erlc` (the qlc parse
/// transform runs here, once) into `dir`, returning the module name.
fn otp_compile_driver(otp_root: &Path, dir: &Path) -> &'static str {
    let erl = dir.join("qlc_engine_battery.erl");
    std::fs::write(&erl, DRIVER).expect("write driver .erl");
    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg(&erl)
        .current_dir(dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(
        status.success(),
        "OTP erlc failed on qlc_engine_battery.erl"
    );
    "qlc_engine_battery"
}

/// A one-line escript runner that adds `dir` to the code path and calls
/// `qlc_engine_battery:main/1`. Both VMs run this same runner over the same
/// `erlc`-produced `.beam`, so the only variable is the VM executing the
/// already-parse-transformed bytecode.
fn write_runner(dir: &Path) -> PathBuf {
    let runner = dir.join("run_qlc_battery.escript");
    let src = format!(
        "#!/usr/bin/env escript\n\
         %%! -mnesia schema_location ram -noshell\n\
         main([WorkDir]) ->\n\
         \x20   code:add_path(\"{}\"),\n\
         \x20   application:set_env(mnesia, schema_location, ram),\n\
         \x20   qlc_engine_battery:main(WorkDir),\n\
         \x20   halt(0).\n",
        dir.display()
    );
    std::fs::write(&runner, src).expect("write runner escript");
    runner
}

/// Run an escript under `bin` (prefixing `escript` for the dream subcommand)
/// and return the `tag|term` result lines, in driver order. The escript
/// compiler / runtime emits `%`-prefixed warnings and operator INFO lines; a
/// result line is exactly `<tag>|<term>`, so keep only lines whose first
/// `|`-delimited field is a non-empty lowercase/digit/underscore tag.
fn run_escript(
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
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn qlc escript");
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

/// Runs the parse-transformed qlc battery on DREAM and the pinned OTP, then
/// compares their stable result lines.
#[test]
fn dream_qlc_engine_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_qlc_engine_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let scratch = support::tempdir("qlc-engine");
    let dir = &*scratch;
    let otp_work = dir.join("otp");
    let dream_work = dir.join("dream");
    std::fs::create_dir(&otp_work).expect("create OTP qlc workspace");
    std::fs::create_dir(&dream_work).expect("create DREAM qlc workspace");

    otp_compile_driver(&otp_root, dir);
    let runner = write_runner(dir);

    // A short oracle result means the driver stopped before the comparison was
    // meaningful.
    let otp_lines = run_escript(
        &otp_bin(&otp_root, "escript"),
        &[],
        &runner,
        &otp_work,
        &otp_root,
    );
    assert!(
        otp_lines.len() >= 50,
        "OTP 29.0.1 qlc battery emitted too few lines ({}):\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_escript(&dream_bin(), &["escript"], &runner, &dream_work, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM qlc results differ from OTP 29.0.1"
    );
}

/// DREAM compiles + loads a parse-transformed `qlc:q` through the `dream
/// escript` *source* path (not precompiled `.beam`), matching OTP. This keeps
/// coverage of the escript source-compile + parse-transform path that the
/// `erlc`-precompiled battery deliberately sidesteps. A single modest query
/// compiles well within budget on both VMs.
#[test]
fn dream_qlc_escript_source_compile_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_qlc_escript_source_compile_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let scratch = support::tempdir("qlc-smoke");
    let dir = &*scratch;
    let otp_work = dir.join("otp");
    let dream_work = dir.join("dream");
    std::fs::create_dir(&otp_work).expect("create OTP qlc workspace");
    std::fs::create_dir(&dream_work).expect("create DREAM qlc workspace");
    let script = dir.join("qlc_smoke.escript");
    std::fs::write(&script, SMOKE_ESCRIPT).expect("write smoke escript");

    let otp_lines = run_escript(
        &otp_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_work,
        &otp_root,
    );
    assert_eq!(
        otp_lines,
        vec!["smoke|[{2,b},{3,c}]".to_string()],
        "sanity: OTP qlc escript smoke output unexpected: {otp_lines:?}"
    );

    let dream_lines = run_escript(&dream_bin(), &["escript"], &script, &dream_work, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM qlc escript source-compile diverged from OTP 29.0.1"
    );
}
