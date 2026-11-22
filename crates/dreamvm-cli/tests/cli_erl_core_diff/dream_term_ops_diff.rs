//! Differential test for the pure `erlang` term operations the BIF gap sweep
//! found missing on DREAM: `append_element/2`, `insert_element/3`,
//! `delete_element/2`, `append/2`, `subtract/2` and `list_to_ref/1`, plus
//! `get_keys/0,1`, `list_to_port/1`, the argument checks of `system_flag/2`,
//! `call_on_load_function/1` and `external_size/1,2`.
//!
//! Every probe runs through the `dreamvm` binary and OTP's own `escript`; the
//! assertion is that DREAM's stdout equals OTP's, line for line, including the
//! exception class and reason of each error case.
//!
//! Skips when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Stdio};
use support::{TempFile, executable_tempfile};

/// `Tag=Outcome` per probe, where `Outcome` is `{ok, Value}` or `{Class, Reason}`.
const PROBE_BODY: &str = r##"
    Pr = fun(K, V) -> io:format("~s=~w~n", [K, V]) end,
    Try = fun(F) -> try {ok, F()} catch C:E -> {C, E} end end,
    Big = lists:seq(1, 5000),
    %% append_element/2
    Pr("append_empty", Try(fun() -> erlang:append_element({}, x) end)),
    Pr("append_some", Try(fun() -> erlang:append_element({a, b}, {c}) end)),
    Pr("append_not_tuple", Try(fun() -> erlang:append_element([a], x) end)),
    %% insert_element/3
    Pr("insert_front", Try(fun() -> erlang:insert_element(1, {a, b}, x) end)),
    Pr("insert_middle", Try(fun() -> erlang:insert_element(2, {a, b}, x) end)),
    Pr("insert_end", Try(fun() -> erlang:insert_element(3, {a, b}, x) end)),
    Pr("insert_empty", Try(fun() -> erlang:insert_element(1, {}, x) end)),
    Pr("insert_zero", Try(fun() -> erlang:insert_element(0, {a}, x) end)),
    Pr("insert_past_end", Try(fun() -> erlang:insert_element(3, {a}, x) end)),
    Pr("insert_negative", Try(fun() -> erlang:insert_element(-1, {a}, x) end)),
    Pr("insert_not_integer", Try(fun() -> erlang:insert_element(a, {a}, x) end)),
    Pr("insert_bignum", Try(fun() -> erlang:insert_element(1 bsl 80, {a}, x) end)),
    Pr("insert_not_tuple", Try(fun() -> erlang:insert_element(1, [a], x) end)),
    %% delete_element/2
    Pr("delete_first", Try(fun() -> erlang:delete_element(1, {a, b, c}) end)),
    Pr("delete_middle", Try(fun() -> erlang:delete_element(2, {a, b, c}) end)),
    Pr("delete_last", Try(fun() -> erlang:delete_element(3, {a, b, c}) end)),
    Pr("delete_only", Try(fun() -> erlang:delete_element(1, {a}) end)),
    Pr("delete_from_empty", Try(fun() -> erlang:delete_element(1, {}) end)),
    Pr("delete_zero", Try(fun() -> erlang:delete_element(0, {a}) end)),
    Pr("delete_past_end", Try(fun() -> erlang:delete_element(2, {a}) end)),
    Pr("delete_not_integer", Try(fun() -> erlang:delete_element(1.0, {a}) end)),
    Pr("delete_not_tuple", Try(fun() -> erlang:delete_element(1, a) end)),
    %% append/2 (the function behind ++)
    Pr("append_lists", Try(fun() -> erlang:append([1, 2], [3]) end)),
    Pr("append_empty_front", Try(fun() -> erlang:append([], [3]) end)),
    Pr("append_empty_back", Try(fun() -> erlang:append([1], []) end)),
    Pr("append_improper_tail", Try(fun() -> erlang:append([1], 2) end)),
    Pr("append_improper_front", Try(fun() -> erlang:append([1 | 2], [3]) end)),
    Pr("append_not_list", Try(fun() -> erlang:append(a, [3]) end)),
    Pr("append_big", Try(fun() -> length(erlang:append(Big, Big)) end)),
    %% subtract/2 (the function behind --)
    Pr("subtract_first_match", Try(fun() -> erlang:subtract([1, 2, 1, 3], [1]) end)),
    Pr("subtract_each_once", Try(fun() -> erlang:subtract([1, 1, 1], [1, 1]) end)),
    Pr("subtract_unmatched", Try(fun() -> erlang:subtract([1, 2], [3]) end)),
    Pr("subtract_exact", Try(fun() -> erlang:subtract([1, 1.0, 2], [1.0]) end)),
    Pr("subtract_nested", Try(fun() -> erlang:subtract([{a, [1]}, {a, [2]}], [{a, [2]}]) end)),
    Pr("subtract_empty_left", Try(fun() -> erlang:subtract([], [1]) end)),
    Pr("subtract_empty_right", Try(fun() -> erlang:subtract([1], []) end)),
    Pr("subtract_improper_left", Try(fun() -> erlang:subtract([1 | 2], [1]) end)),
    Pr("subtract_improper_right", Try(fun() -> erlang:subtract([1], [1 | 2]) end)),
    Pr("subtract_not_list", Try(fun() -> erlang:subtract(a, [1]) end)),
    Pr("subtract_big", Try(fun() -> erlang:subtract(Big, lists:reverse(Big)) end)),
    Pr("subtract_big_dups",
       Try(fun() -> length(erlang:subtract(Big ++ Big, Big)) end)),
    %% list_to_ref/1: a printed reference round-trips; malformed text is badarg.
    Pr("list_to_ref_round_trip",
       Try(fun() -> R = make_ref(), R =:= erlang:list_to_ref(erlang:ref_to_list(R)) end)),
    %% Every kind of local reference reads back to itself, aliases included.
    Pr("list_to_ref_round_trip_kinds",
       Try(fun() ->
               Kinds = [make_ref(), alias(), alias([reply]),
                        monitor(process, self()),
                        erlang:start_timer(60000, self(), tick)],
               [R =:= erlang:list_to_ref(erlang:ref_to_list(R)) || R <- Kinds]
           end)),
    Pr("list_to_ref_is_ref",
       Try(fun() -> is_reference(erlang:list_to_ref("#Ref<0.1.2.3>")) end)),
    Pr("list_to_ref_prints_back",
       Try(fun() -> erlang:ref_to_list(erlang:list_to_ref("#Ref<0.1.2.3>")) end)),
    Pr("list_to_ref_garbage", Try(fun() -> erlang:list_to_ref("hello") end)),
    Pr("list_to_ref_empty", Try(fun() -> erlang:list_to_ref("") end)),
    Pr("list_to_ref_one_number", Try(fun() -> erlang:list_to_ref("#Ref<0>") end)),
    Pr("list_to_ref_no_close", Try(fun() -> erlang:list_to_ref("#Ref<0.1.2.3") end)),
    Pr("list_to_ref_trailing", Try(fun() -> erlang:list_to_ref("#Ref<0.1.2.3>x") end)),
    Pr("list_to_ref_not_list", Try(fun() -> erlang:list_to_ref(a) end)),
    Pr("list_to_ref_binary", Try(fun() -> erlang:list_to_ref(<<"#Ref<0.1.2.3>">>) end)),
    Pr("list_to_ref_improper", Try(fun() -> erlang:list_to_ref([$# | a]) end)),
    %% port_set_data/2, port_get_data/1: a per-port data cell
    Pr("port_data_cell",
       Try(fun() ->
           P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
           Initial = erlang:port_get_data(P),
           SetImmediate = erlang:port_set_data(P, 42),
           Immediate = erlang:port_get_data(P),
           Compound = {data, [1, 2, 3], <<"payload">>, #{k => make_ref()}},
           SetBig = erlang:port_set_data(P, Compound),
           Back = erlang:port_get_data(P),
           register(data_port, P),
           ByName = {erlang:port_set_data(data_port, named), erlang:port_get_data(P),
                     erlang:port_get_data(data_port)},
           port_close(P),
           {Initial, SetImmediate, Immediate, SetBig, Back =:= Compound, ByName}
       end)),
    Pr("port_data_closed",
       Try(fun() ->
           P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
           ok = erlang:port_set_data(P, x) =:= true andalso ok,
           port_close(P),
           [begin try F() catch error:badarg -> badarg end end
            || F <- [fun() -> erlang:port_get_data(P) end,
                     fun() -> erlang:port_set_data(P, y) end]]
       end)),
    Pr("port_data_bad_port",
       Try(fun() ->
           [begin try F() catch error:badarg -> badarg end end
            || F <- [fun() -> erlang:port_get_data(self()) end,
                     fun() -> erlang:port_set_data(self(), 1) end,
                     fun() -> erlang:port_get_data(no_such_port_name) end,
                     fun() -> erlang:port_set_data(no_such_port_name, 1) end,
                     fun() -> erlang:port_get_data("x") end]]
       end)),
    %% get_keys/0,1: the process dictionary's keys
    Pr("get_keys_all",
       Try(fun() ->
           put(k1, v), put(k2, w), put({k, 3}, v), put(k4, [v]),
           lists:sort(erlang:get_keys())
       end)),
    Pr("get_keys_value",
       Try(fun() ->
           put(k1, v), put(k2, w), put({k, 3}, v), put(k4, [v]), put(k5, 1),
           {lists:sort(erlang:get_keys(v)), erlang:get_keys(w), erlang:get_keys(1.0),
            erlang:get_keys(1), erlang:get_keys([v]), erlang:get_keys(nope)}
       end)),
    Pr("get_keys_empty", Try(fun() -> erlang:erase(), {erlang:get_keys(), erlang:get_keys(a)} end)),
    %% list_to_port/1
    Pr("list_to_port_round_trip",
       Try(fun() ->
           lists:all(fun(P) -> erlang:list_to_port(erlang:port_to_list(P)) =:= P end,
                     erlang:ports())
       end)),
    Pr("list_to_port_is_port",
       Try(fun() -> is_port(erlang:list_to_port("#Port<0.1234>")) end)),
    Pr("list_to_port_prints_back",
       Try(fun() -> erlang:port_to_list(erlang:list_to_port("#Port<0.1234>")) end)),
    Pr("list_to_port_leading_zeros",
       Try(fun() -> erlang:port_to_list(erlang:list_to_port("#Port<00.007>")) end)),
    [Pr("list_to_port_bad_" ++ Tag, Try(fun() -> erlang:list_to_port(Bad) end))
     || {Tag, Bad} <- [{"channel", "#Port<1.2>"}, {"trailing", "#Port<0.2>x"},
                       {"no_number", "#Port<0.>"}, {"no_dot", "#Port<02>"},
                       {"empty", ""}, {"not_list", a}, {"improper", [$# | a]},
                       {"binary", <<"#Port<0.2>">>}, {"sign", "#Port<0.-2>"},
                       {"too_long", "#Port<0.00000000000000000000000000000002>"}]],
    Pr("list_to_port_live_port",
       Try(fun() ->
           P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
           Same = erlang:list_to_port(erlang:port_to_list(P)) =:= P,
           port_close(P),
           Same
       end)),
    %% ports survive term_to_binary/binary_to_term, plain and `local`
    Pr("port_etf_round_trip",
       Try(fun() ->
           P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
           R = [binary_to_term(term_to_binary(P)) =:= P,
                binary_to_term(term_to_binary(P, [local])) =:= P,
                binary_to_term(term_to_binary({P, [P]}, [compressed])) =:= {P, [P]}],
           port_close(P),
           R
       end)),
    %% ports opened from processes on different schedulers: printing,
    %% list_to_port, term order (by port number) and ETF all agree
    Pr("ports_from_many_processes",
       Try(fun() ->
           Self = self(),
           Ports = [begin
                        spawn(fun() ->
                            Opened = open_port({spawn_executable, "/bin/cat"}, [binary]),
                            Self ! {opened, I, Opened},
                            receive stop -> ok end
                        end),
                        receive {opened, I, Port} -> Port end
                    end || I <- lists:seq(1, 8)],
           Number = fun(P) ->
                        "#Port<0." ++ N = erlang:port_to_list(P),
                        list_to_integer(lists:droplast(N))
                    end,
           Result = {[erlang:list_to_port(erlang:port_to_list(P)) || P <- Ports] =:= Ports,
                     lists:all(fun(P) ->
                                   lists:flatten(io_lib:format("~p", [P])) =:= erlang:port_to_list(P)
                               end, Ports),
                     lists:sort(Ports) =:= lists:sort(fun(A, B) -> Number(A) =< Number(B) end, Ports),
                     lists:all(fun({A, B}) -> (A < B) =:= (Number(A) < Number(B)) end,
                               [{A, B} || A <- Ports, B <- Ports]),
                     [binary_to_term(term_to_binary(P)) || P <- Ports] =:= Ports},
           [port_close(P) || P <- Ports],
           Result
       end)),
    %% a `local` encoding names this node as NIL: pid, port and reference sizes
    Pr("external_size_local_identities",
       Try(fun() ->
           P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
           Sizes = [{erlang:external_size(T, [local]), byte_size(term_to_binary(T, [local])),
                     erlang:external_size(T) - erlang:external_size(T, [local])}
                    || T <- [self(), P, make_ref(), {self(), P, make_ref()}]],
           port_close(P),
           Sizes
       end)),
    %% term_to_iovec/1,2: the segments concatenate to term_to_binary's result
    Pr("term_to_iovec_concatenation",
       Try(fun() ->
           Terms = [a, {1, "two", 3.0, #{k => <<"v">>}}, lists:seq(1, 100), make_ref(), self(),
                    <<"small">>, binary:copy(<<"x">>, 1000)],
           [begin
                IoV = erlang:term_to_iovec(T),
                {is_list(IoV), lists:all(fun is_binary/1, IoV), IoV =/= [],
                 iolist_to_binary(IoV) =:= term_to_binary(T),
                 iolist_to_binary(erlang:term_to_iovec(T, [{compressed, 3}])) =:=
                     term_to_binary(T, [{compressed, 3}]),
                 binary_to_term(iolist_to_binary(erlang:term_to_iovec(T, [local]))) =:= T}
            end || T <- Terms]
       end)),
    %% the segment list and, for `local`, whether the iovec's hash is the flat one
    Pr("term_to_iovec_segments",
       Try(fun() ->
           Back = binary:copy(<<"abcdefghijklmnop">>, 300),
           Part = binary:part(Back, 0, 4096),
           Part2 = binary:part(Back, 10, 4000),
           Whole = binary:copy(<<"x">>, 1000),
           Small = binary:copy(<<"y">>, 64),
           Terms = [Whole, {Whole, 1}, {a, Whole}, Part, {Part, 1}, Part2, {Whole, Whole},
                    {Part, Part2, a}, {Small, Whole}, <<1:3>>, {Part, <<5:3>>}, [Whole | Part]],
           [begin
                Flat = term_to_binary(T, [local]),
                Iov = erlang:term_to_iovec(T, [local]),
                <<_:2/binary, FlatHash:32, FlatBody/binary>> = Flat,
                <<_:2/binary, IovHash:32, IovBody/binary>> = iolist_to_binary(Iov),
                {[byte_size(S) || S <- erlang:term_to_iovec(T)],
                 [byte_size(S) || S <- Iov],
                 [binary:referenced_byte_size(S) || S <- Iov],
                 FlatBody =:= IovBody, FlatHash =:= IovHash}
            end || T <- Terms]
       end)),
    %% lists:keyfind/keymember/keysearch: a small-integer key compares each float element
    %% with the key cast to a double (erl_bif_lists.c); other keys compare with ==
    Pr("key_search_numeric",
       Try(fun() ->
           Small = 9007199254740993, Fl = 9007199254740992.0,
           Edge = (1 bsl 59) - 1, Under = -(1 bsl 59),
           Cases = [{Small, [{Fl, a}]}, {Fl, [{Small, a}]}, {-Small, [{-Fl, a}]},
                    {Small, [{9007199254740992, a}]}, {1, [{1.0, x}]}, {1.0, [{1, x}]},
                    {Edge, [{float(Edge), m}]}, {Under, [{float(Under), m}]},
                    {1 bsl 59, [{float(1 bsl 59), b}]}, {(1 bsl 59) + 1, [{float(1 bsl 59), b}]},
                    {(1 bsl 60) - 1, [{float((1 bsl 60) - 1), m}]},
                    {a, [{a, 1}, {b, 2}]}, {2, [a, {1}, {2, z}]}],
           [{lists:keyfind(K, 1, L), lists:keymember(K, 1, L), lists:keysearch(K, 1, L)}
            || {K, L} <- Cases]
       end)),
    Pr("key_search_bad_pos",
       [Try(fun() -> F(a, P, []) end)
        || F <- [fun lists:keyfind/3, fun lists:keymember/3, fun lists:keysearch/3],
           P <- [0, -1, 1 bsl 59, 1 bsl 60, 1 bsl 100, a, 1.0]]),
    Pr("key_search_improper", [Try(fun() -> F(a, 1, [{a} | b]) end) || F <- [fun lists:keyfind/3, fun lists:keymember/3, fun lists:keysearch/3]]),
    [Pr("term_to_iovec_bad_" ++ Tag, Try(fun() -> erlang:term_to_iovec(a, Opts) end))
     || {Tag, Opts} <- [{"atom", [bogus]}, {"iovec", [iovec]}, {"level", [{compressed, 10}]},
                        {"version", [{minor_version, 3}]}, {"improper", [compressed | x]},
                        {"local_det", [local, deterministic]}]],
    %% system_flag/2: an argument OTP rejects is badarg, not an undefined function
    Pr("system_flag_ref", Try(fun() -> erlang:system_flag(make_ref(), 1) end)),
    Pr("system_flag_unknown", Try(fun() -> erlang:system_flag(no_such_flag, 1) end)),
    Pr("system_flag_not_atom", Try(fun() -> erlang:system_flag("backtrace_depth", 1) end)),
    Pr("system_flag_bad_value", Try(fun() -> erlang:system_flag(backtrace_depth, {}) end)),
    %% debug_flags answers true for any value; scheduling_statistics takes three atoms
    Pr("system_flag_debug_flags", [Try(fun() -> erlang:system_flag(debug_flags, V) end) || V <- [0, foo, {}, "x", 1.5]]),
    Pr("system_flag_sched_stats",
       [Try(fun() -> erlang:system_flag(scheduling_statistics, V) end)
        || V <- [disable, enable, clear, disable, other, 0, "enable", {enable}]]),
    %% internal_cpu_topology: the flat {cpu, ...} form; the answer is the previous
    %% topology, so set one, then read it back by replacing it with `undefined`
    Pr("system_flag_internal_cpu_topology",
       Try(fun() ->
           Topo = [{cpu,-1,1,-1,2,0,2}, {cpu,-1,0,-1,0,1,0}, {cpu,-1,0,-1,0,0,1}],
           _ = erlang:system_flag(internal_cpu_topology, Topo),
           Read = erlang:system_flag(internal_cpu_topology, Topo),
           Back = erlang:system_flag(internal_cpu_topology, undefined),
           {Read, Back}
       end)),
    Pr("system_flag_internal_cpu_topology_nodes",
       Try(fun() ->
           Topo = [{cpu,0,0,-1,0,0,0}, {cpu,1,1,-1,0,0,1}],
           _ = erlang:system_flag(internal_cpu_topology, Topo),
           erlang:system_flag(internal_cpu_topology, undefined)
       end)),
    Pr("system_flag_internal_cpu_topology_bad",
       [Try(fun() -> erlang:system_flag(internal_cpu_topology, V) end)
        || V <- [[], a, 1, {cpu}, [a], [{cpu,-1,0,-1,0,0}], [{foo,-1,0,-1,0,0,0}],
                 [{cpu,-2,0,-1,0,0,0}], [{cpu,-1,65536,-1,0,0,0}],
                 [{cpu,-1,0,-1,0,0,1}, {cpu,-1,0,-1,0,1,1}],
                 [{cpu,-1,0,-1,0,0,1}, {cpu,-1,0,-1,0,0,2}],
                 [{cpu,0,0,0,0,0,0}], [{cpu,-1,0,-1,0,0,0}, {cpu,0,0,-1,0,1,1}],
                 [{cpu,-1,0,-1,0,0,0} | tail]]]),
    %% lists:seq/2,3: small integers take the native path; bignum endpoints, invalid ranges
    %% and very long ranges run lists.erl, so every exception is OTP's own
    Pr("lists_seq_ok",
       Try(fun() ->
           B = 1 bsl 60,
           [lists:seq(1, 5), lists:seq(5, 4), lists:seq(1, 10, 3), lists:seq(10, 1, -4),
            lists:seq(5, 5, 0), lists:seq(7, 6, 5), lists:seq(B - 3, B + 2),
            lists:seq(B - 150, B + 149) =:= [X || X <- lists:seq(B - 150, B + 149)],
            length(lists:seq(B - 150, B + 149)), lists:seq(-B - 2, -B + 1),
            lists:seq(B, B + 10, 5), lists:seq(B + 10, B, -5), lists:seq(1, 0, 1),
            lists:sum(lists:seq(1, 100000))]
       end)),
    Pr("lists_seq_bad",
       [Try(fun() -> apply(lists, seq, A) end)
        || A <- [[5, 3], [a, 1], [1, a], [1.0, 2], [1, 2.0], [(1 bsl 70), 1],
                 [5, 3, 2], [5, 2, 2], [5, 8, -2], [5, 6, 0], [1, 2, a], [1, 2, 1.0],
                 [1, 2, 0], [(1 bsl 60), 1, 1], [1, 5, (1 bsl 62)], [1, 5, -(1 bsl 62)]]]),
    Pr("system_flag_negative", Try(fun() -> erlang:system_flag(backtrace_depth, -1) end)),
    %% call_on_load_function/1: a direct call is badarg on a JIT emulator
    Pr("call_on_load_loaded", Try(fun() -> erlang:call_on_load_function(lists) end)),
    Pr("call_on_load_unknown", Try(fun() -> erlang:call_on_load_function(no_such_module) end)),
    Pr("call_on_load_not_atom", Try(fun() -> erlang:call_on_load_function(1) end)),
    %% external_size/1,2: the size of the plain encoding
    Pr("external_size_terms",
       Try(fun() ->
           Ts = [a, 1, -1, 1 bsl 70, 1.5, "abc", [1, 2 | 3], {x, y}, #{a => 1}, <<1, 2>>,
                 <<1:3>>, fun erlang:is_atom/1, {}, [], lists:seq(1, 300)],
           [{erlang:external_size(T), byte_size(term_to_binary(T))} || T <- Ts]
       end)),
    Pr("external_size_compressed_is_ignored",
       Try(fun() ->
           T = lists:duplicate(500, a),
           {erlang:external_size(T, [compressed]), erlang:external_size(T, [{compressed, 9}]),
            erlang:external_size(T)}
       end)),
    Pr("external_size_versions",
       Try(fun() ->
           T = {1.5, 'é', "x"},
           [erlang:external_size(T, [{minor_version, V}]) || V <- [0, 1, 2]]
       end)),
    Pr("external_size_deterministic",
       Try(fun() -> erlang:external_size(#{b => 1, a => 2}, [deterministic]) end)),
    [Pr("external_size_bad_" ++ Tag, Try(fun() -> erlang:external_size(a, Opts) end))
     || {Tag, Opts} <- [{"atom", [bogus]}, {"level", [{compressed, 10}]},
                        {"version", [{minor_version, 3}]}, {"improper", [compressed | x]},
                        {"not_list", compressed}, {"tuple", [{x, 1}]},
                        {"local_det", [local, deterministic]}]],
    halt(0).
"##;

fn write_probe_escript() -> TempFile {
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("term-ops", ".escript", src)
}

/// The `key=value` probe lines a runtime printed for `script`.
fn probe_lines(command: &mut Command) -> String {
    let out = command
        .stdin(Stdio::null())
        .output()
        .expect("spawn probe runtime");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect()
}

fn run_otp(otp_root: &Path, script: &Path) -> String {
    probe_lines(Command::new(support::tool_bin(otp_root, "escript")).arg(script))
}

fn run_dream(otp_root: &Path, script: &Path) -> String {
    probe_lines(
        Command::new(support::dream_bin())
            .arg("escript")
            .arg(script)
            .env("DREAM_OTP_ROOT", otp_root)
            .env("RUST_LOG", "off"),
    )
}

#[test]
fn term_operations_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_term_ops_diff requires mise OTP 29.0.5");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: the oracle ran the whole battery and exercised both outcomes.
    assert!(
        otp.contains("insert_middle={ok,{a,x,b}}\n")
            && otp.contains("delete_first={ok,{b,c}}\n")
            && otp.contains("subtract_first_match={ok,[2,1,3]}\n")
            && otp.contains("append_not_tuple={error,badarg}\n"),
        "OTP sanity: the probe battery did not run; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);
    assert_eq!(
        dream, otp,
        "DREAM term operations diverged from OTP-29.\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
