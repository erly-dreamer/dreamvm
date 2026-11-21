//! Differential test for `erlang:match_spec_test/3` (and `ets:test_ms/2`, which
//! calls it): the lint messages OTP's match-spec compiler produces, the flags,
//! and a run of the spec that lints clean, for the table and trace dialects.
//!
//! Every probe runs through the `dreamvm` binary and OTP's own `escript`; the
//! assertion is that DREAM's stdout equals OTP's, line for line, including
//! each diagnostic's exact text and order.
//!
//! Skips when the mise-pinned OTP is not installed.

mod support;

use std::path::Path;
use std::process::{Command, Stdio};
use support::{TempFile, executable_tempfile};

const PROBE_BODY: &str = r##"
    Pr = fun(K, V) -> io:format("~s=~w~n", [K, V]) end,
    Run = fun(Group, Cases) ->
        lists:foldl(
          fun({Against, Spec, Type}, N) ->
              Tag = lists:flatten(io_lib:format("~s_~3..0w", [Group, N])),
              Pr(Tag, test(Against, Spec, Type)),
              N + 1
          end, 1, Cases)
    end,
    Obj = {1, 2.5, abc, <<"bin">>, [1, 2, 3], {a, b}, #{k => v}, 7},
    Head = {'$1', '$2', '$3', '$4', '$5', '$6', '$7', '$8'},
    E = fun(Expr) -> {Obj, [{Head, [], [Expr]}], table} end,
    G = fun(Guard) -> {Obj, [{Head, [Guard], [true]}], table} end,
    Tr = fun(Spec) -> {[a, 1.5, <<"b">>], Spec, trace} end,
    TrB = fun(Body) -> {[a, 1.5, <<"b">>], [{['$1', '$2', '$3'], [], Body}], trace} end,
    TrG = fun(Guard) -> {[a, 1.5, <<"b">>], [{['$1', '$2', '$3'], [Guard], []}], trace} end,
    %% The spec as a whole, and each clause's shape
    Run(shape, [
        {a, [], table}, {a, [], trace}, {a, a, table}, {a, {}, table}, {a, [{'_', [], [true]} | x], table},
        {a, [a], table}, {a, [{a, b}], table}, {a, [{a, b, c, d}], table},
        {a, [{'_', [], [true]}, {a, b}], table}, {[a], [{[a | b], [], []}], trace},
        {[a], [{[a, b | c], [], []}], trace}, {[a], [{[a | '_'], [], []}], trace},
        {[a, b], [{[a | '_'], [], [{message, '$_'}]}], trace},
        {[a, b], [{[a, b | '_'], [], [{message, '$_'}]}], trace},
        {[a], [{[a, b | '_'], [], [{message, '$_'}]}], trace},
        {[], [{[], [], [{message, '$_'}]}], trace}, {[], [{'_', [], []}], trace},
        {[a | b], [{['_'], [], []}], trace}, {a, [{'_', [], [true]}], trace}, {a, [{'_', [], [true]}], bogus},
        {a, [{'_', [], [true]}], 1}, {[a], [{['$1'], [], ['$1']}], "trace"}
    ]),
    %% Heads
    Run(head, [
        {a, [{#{'$1' => a}, [], [true]}], table}, {a, [{#{'_' => a}, [], [true]}], table},
        {a, [{#{x => #{'$2' => a}}, [], [true]}], table}, {[a], [{[#{'_' => 1}], [], []}], trace},
        {[a], [{a, [], []}], trace}, {[a], [{1, [], []}], trace}, {[a], [{#{}, [], []}], trace},
        {[a], [{1.5, [], []}], trace}, {[a], [{<<"x">>, [], []}], trace}, {[a], [{'$1', [], [{message, '$1'}]}], trace},
        {[a], [{'_', [], [{message, '$_'}]}], trace}, {[a], [{{'$1'}, [], [{message, '$1'}]}], trace},
        {[a], [{{}, [], []}], trace}, {a, [{a, [], [true]}, {#{'$1' => 1}, [], [true]}], table},
        {a, [{#{'$1' => 1}, [], [true]}, {#{'_' => 1}, [], [true]}], table},
        {a, [{{a, #{'$1' => 1}}, [], [true]}], table}, {[#{'$1' => 1}], [{[#{'$1' => 1}], [], []}], trace}
    ]),
    %% Guards and bodies that are not lists, and the body a table spec requires
    Run(lists, [
        {a, [{'_', a, [true]}], table}, {a, [{'_', [true | a], [true]}], table},
        {a, [{'_', [], []}], table}, {a, [{'_', [], a}], table}, {a, [{'_', [], [true | a]}], table},
        {a, [{'_', a, a}], table}, {a, [{'_', [true], a}], table}, {[a], [{['_'], [], a}], trace},
        {[a], [{['_'], a, []}], trace}, {[a], [{['_'], [], [true | a]}], trace}, {[a], [{['_'], [true | a], []}], trace},
        {[a], [{['_'], {}, {}}], trace}, {a, [{'_', [], [true]}, {'_', a, [true]}], table},
        {a, [{'_', a, [true]}, {'_', [], a}], table}, {a, [{'_', [{foo}], a}], table}
    ]),
    %% Variables
    Run(vars, [
        {a, [{'_', ['$1'], [true]}], table}, {a, [{'_', [], ['$2']}], table},
        {a, [{'$1', [{is_atom, '$2'}], ['$3']}], table}, {a, [{'$1', [{is_atom, '$1'}], ['$1', '$2', '$$']}], table},
        {a, [{'$1', [], ['$9']}, {'$2', [], ['$3']}], table}, {a, [{'$30', [{is_atom, '$40'}], ['$50']}], table},
        {a, [{'$30', [{is_atom, '$40'}], ['$50']}, {'$2', [], ['$7']}], table},
        {a, [{'$1', [{is_atom, '$25'}], ['$1']}], table}, {a, [{'$24', [{is_atom, '$24'}], ['$1']}], table},
        {a, [{{'$100', '$5'}, [], ['$7']}], table}, {a, [{'$1', [], ['$0']}], table},
        {a, [{'$1', [], ['$00']}], table}, {a, [{'$1', [], ['$01']}], table}, {a, [{'$1', [], ['$1a']}], table},
        {a, [{'$1', [], ['$4294967297']}], table}, {a, [{'$1', [], ['$4294967296']}], table},
        {a, [{'$1', [], ['$2147483648']}], table}, {a, [{{'$100', '$5'}, [{foo, '$100'}], [{{'$7', '$5'}}]}], table},
        {a, [{{'$100', '$5'}, [], [{{'$7', '$5'}}]}], table}
    ]),
    %% Expressions that are neither a call nor a tuple
    Run(exprs, [
        {a, [{'_', [{1, 2}], [true]}], table}, {a, [{'_', [{}], [true]}], table}, {a, [{'$1', [{'$1'}], [true]}], table},
        {a, [{'_', [{[a], b}], [true]}], table}, {a, [{'_', [{<<"x">>, 2}], [true]}], table},
        {a, [{'_', [{1.5}], [true]}], table}, {a, [{'_', [], [{'Foo bar', 1}]}], table},
        {a, [{'_', [], [{{{}}}]}], table}, {a, [{'_', [], [{{}}]}], table}, {a, [{'_', [], [{{a, '$9'}}]}], table},
        {a, [{'_', [], [{{a, {b}}}]}], table}, {a, [{'_', [], [{{a, {{b}}}}]}], table},
        {a, [{'_', [], [{{a, {c, {1, 2}}}}]}], table},
        {a, [{'_', [], [{1, "a long string that goes on and on and on and on and on and on and on and on and on"}]}], table},
        {a, [{'_', [], [{1, {1.5, -2, 100000000000000000000, "str", [1, 2 | 3], <<1, 2>>, <<"x\"y">>, 'a@b', '', 'A', #{a => 1, b => [x]}}}]}], table},
        {a, [{'_', [], [{1, <<1:3>>, [], {}, 'q\nr', "a\"b\nc", [0, 1], [255, 160]}]}], table},
        {a, [{'_', [], [{1, 1.0e30, -0.0, 123456.789, 1.0e-10}]}], table}
    ]),
    %% Function calls: unknown, wrong arity, wrong context
    Run(calls, [
        {a, [{'_', [], [{foo}]}], table}, {a, [{'_', [], [{foo, 1}]}], table}, {a, [{'_', [], [{foo, '$9', '$8'}]}], table},
        {a, [{'_', [{foo, 1, 2, 3}], [true]}], table}, {a, [{'_', [], [{is_atom}]}], table},
        {a, [{'_', [], [{is_atom, a, b}]}], table}, {a, [{'_', [], [{'$_'}]}], table}, {a, [{'_', [], [{'$$', 1}]}], table},
        {a, [{'_', [], [{get_tcw}]}], table}, {a, [{'_', [{get_tcw}], [true]}], table}, {a, [{'_', [], [{set_tcw, 1}]}], table},
        {a, [{'_', [{set_tcw, 1}], [true]}], table}, {a, [{'_', [], [{set_tcw_fake, 1}]}], table},
        {a, [{'_', [], [{set_tcw}]}], table}, {a, [{'_', [], [{set_tcw, 1, 2}]}], table},
        {a, [{'_', [], [{element, 1, 2, 3}]}], table}, {a, [{'_', [], [{binary_part, 1}]}], table},
        {a, [{'_', [], [{self, 1}]}], table}, {a, [{'_', [], [{erlang, element, 1, 2}]}], table},
        TrG({get_tcw}), TrB([{get_tcw}]), TrB([{set_tcw, 1}]), TrG({set_tcw, 1}), TrB([{set_tcw_fake, 1}]),
        TrB([{set_tcw}]), TrB([{foo, '$9'}]), TrB([{unknown_fun}])
    ]),
    %% Special forms: wrong dialect, guard context, wrong arity
    Forms = [const, 'and', 'or', 'andalso', 'andthen', 'orelse', self, message, is_seq_trace, set_seq_token,
             get_seq_token, return_trace, exception_trace, display, process_dump, enable_trace, disable_trace,
             trace, caller, caller_line, current_stacktrace, silent],
    Calls = fun(Form) -> [{Form}, {Form, a}, {Form, a, b}, {Form, a, b, c}, {Form, a, b, c, d}] end,
    [Run("table_" ++ atom_to_list(F), [{a, [{'_', [], [Call]}], table} || Call <- Calls(F)]) || F <- Forms],
    [Run("table_guard_" ++ atom_to_list(F), [{a, [{'_', [Call], [true]}], table} || Call <- Calls(F)]) || F <- Forms],
    [Run("trace_body_" ++ atom_to_list(F), [TrB([Call]) || Call <- Calls(F)]) || F <- Forms],
    [Run("trace_guard_" ++ atom_to_list(F), [TrG(Call) || Call <- Calls(F)]) || F <- Forms],
    Run(stacktrace, [
        TrB([{current_stacktrace, a}]), TrB([{current_stacktrace, -1}]), TrB([{current_stacktrace, 1.0}]),
        TrB([{current_stacktrace, 100000000000000000000}]), TrB([{current_stacktrace, 576460752303423488}]),
        TrB([{current_stacktrace, '$1'}]), TrB([{current_stacktrace, {const, 1}}])
    ]),
    %% Arguments of calls are linted, last to first; errors accumulate within a clause
    Run(order, [
        {a, [{'_', [{is_atom, '$1'}, {is_atom, '$2'}], [{{'$3', '$4'}}, ['$5', '$6']]}], table},
        {a, [{'_', [{'andalso', '$1', '$2', '$3'}], [{'orelse', '$4', '$5'}, {'and', '$6', '$7'}, {'or', '$8', '$9'}]}], table},
        {a, [{'_', [{max, '$1', '$2'}], [{element, '$3', '$4'}]}], table},
        {a, [{'_', [{foo, '$1'}, bar], [{baz, '$2'}]}], table},
        {a, [{'$1', [{foo, '$1'}], [{bar, '$1'}]}, {'$2', [{baz, '$2'}], [{qux, '$2'}]}], table},
        {a, [{'_', [], [#{'$7' => '$8', '$5' => '$6'}]}], table},
        {a, [{'_', [], [#{a => '$1', b => '$2', c => {foo}}]}], table},
        {a, [{'_', [], [#{{foo, '$1'} => {bar, '$2'}}]}], table},
        {a, [{'_', [], [[{foo}, {bar}, '$1' | {baz}]]}], table},
        {a, [{'_', [], [{{{foo}, {bar}}}]}], table},
        {a, [{'_', [], [{const, {foo}}, {const, '$1'}]}], table},
        {a, [{'_', [], [{const}, {const, 1, 2}]}], table},
        {a, [{'_', [], [{'and'}, {'or'}, {'andalso'}, {'orelse'}, {'andthen'}]}], table},
        {a, [{'_', [], [{self, 1}, {self}]}], table},
        TrB([{message, {foo}}, {display, {bar}}, {silent, {baz}}]),
        TrB([{set_seq_token, {foo}, {bar}}, {enable_trace, {foo}, {bar}}, {disable_trace, {foo}}]),
        TrB([{trace, {foo}, {bar}, {baz}}, {trace, {foo}, {bar}}]),
        {[a], [{['$1'], [{foo}], [{bar}]}, {['$2'], [{foo}], [{bar}]}], trace}
    ]),
    %% Large maps and restarts of the variable table
    Big = maps:from_list([{I, I} || I <- lists:seq(1, 40)]),
    BigVars = maps:from_list([{I, list_to_atom("$" ++ integer_to_list(I + 100))} || I <- lists:seq(1, 40)]),
    Run(maps, [
        {a, [{'_', [], [Big]}], table}, {a, [{'_', [], [BigVars]}], table},
        {a, [{'_', [], [maps:put(extra, {foo}, Big)]}], table}
    ]),
    %% The flags and results of specs that lint clean: table
    Run(table_ok, [
        {{1, x}, [{{'$1', '$2'}, [{'>', '$1', 0}], ['$2']}], table},
        {{1, x}, [{{'$1', '$2'}, [{'>', '$1', 5}], ['$2']}], table},
        {{1, x}, [{{'$1', '$2'}, [{'>', '$1', 5}], ['$2']}, {'_', [], [other]}], table},
        {{1, x}, [{'$1', [], ['$$']}], table}, {{1, x}, [{{'$1', '$2'}, [], ['$$', '$_']}], table},
        {{1, x}, [{{'$1', '$2'}, [], [{{'$2', '$1'}}]}], table}, {{1, x}, [{{'$1', '$2'}, [], [['$2', '$1']]}], table},
        {{1, x}, [{{'$1', '$2'}, [], [[a, {const, {1, '$1'}}, '$1' | '$2']]}], table},
        {{1, x}, [{{'$1', '$1'}, [], [dup]}], table}, {{1, 1}, [{{'$1', '$1'}, [], [dup]}], table},
        {{1, 1.0}, [{{'$1', '$1'}, [], [dup]}], table}, {{1, 1.0}, [{{'$1', 1.0}, [], [float]}], table},
        {{1, 0.0}, [{{'$1', -0.0}, [], [float]}], table}, {{1, -0.0}, [{{'$1', -0.0}, [], [float]}], table},
        {{1, 2}, [{{1, '_'}, [], [skip]}], table}, {[a, b | c], [{[a, b | '$1'], [], ['$1']}], table},
        {[a, b | c], [{[a | '$1'], [], ['$1']}], table}, {[a, b], [{[a, b | '$1'], [], ['$1']}], table},
        {#{a => 1, b => 2}, [{#{a => '$1'}, [], ['$1']}], table}, {#{a => 1}, [{#{a => '$1', b => '$2'}, [], ['$1']}], table},
        {#{a => 1}, [{#{b => '$1'}, [], ['$1']}], table}, {#{1 => x}, [{#{1.0 => '$1'}, [], ['$1']}], table},
        {#{1 => x}, [{#{1 => '$1'}, [], [#{'$1' => '$1'}]}], table}, {#{a => 1}, [{'$1', [], [#{k => '$1', {const, k} => 2}]}], table},
        {big, [{'_', [], [100000000000000000000, -100000000000000000000, 1.5, <<"bin">>, <<1:3>>]}], table},
        {<<1:3>>, [{<<1:3>>, [], [yes]}], table}, {<<1:4>>, [{<<1:3>>, [], [yes]}], table},
        {<<"abc">>, [{<<"abc">>, [], [yes]}], table}, {100000000000000000000, [{100000000000000000000, [], [yes]}], table},
        {100000000000000000000, [{100000000000000000001, [], [yes]}], table},
        {{a, {b, c}}, [{{a, {b, '$1'}}, [], ['$1']}], table}, {{a, {b, c}}, [{{a, {'$1', '$2'}}, [], ['$$']}], table},
        {{1, 2}, [{{'$1', '$2'}, [{'>', '$2', '$1'}, {is_integer, '$1'}], [yes]}], table},
        {{1, 2}, [{{'$1', '$2'}, [{'>', '$2', '$1'}, {is_atom, '$1'}], [yes]}], table},
        {x, [{'$1', [], [{const, '$1'}, {const, '$_'}, '$_', '$$', {self}]}], table},
        {x, [{'$1', [], [{'=:=', {self}, {const, a}}]}], table},
        {{1, 2}, [{{'$1', '$2'}, [], [{'+', '$1', '$2'}]}, {'_', [], [other]}], table},
        {{1, 2}, [{{'$1', '$2'}, [], [{'+', '$1', {foo}}]}], table},
        {{1, 2}, [{{'$1', '$2'}, [], [{display, '$1'}]}], table},
        {{1, 2}, [{{'$1', '$2'}, [], [{message, '$1'}]}], table}
    ]),
    Run(self_ok, [
        {x, [{'_', [], [{self}]}], table}
    ]),
    %% Every guard function, on good and bad arguments
    Run(bif, [
        E({is_atom, '$3'}), E({is_atom, '$1'}), E({is_float, '$2'}), E({is_float, '$1'}), E({is_integer, '$1'}),
        E({is_integer, '$2'}), E({is_integer, '$1', 0, 5}), E({is_integer, '$1', 2, 5}), E({is_integer, '$2', 0, 5}),
        E({is_integer, '$1', '$3', 5}), E({is_integer, '$1', 0, '$2'}), E({is_list, '$5'}), E({is_list, []}),
        E({is_list, '$1'}), E({is_number, '$2'}), E({is_number, '$3'}), E({is_pid, '$1'}), E({is_pid, {self}}),
        E({is_port, '$1'}), E({is_reference, '$1'}), E({is_tuple, '$6'}), E({is_tuple, {{}}}), E({is_map, '$7'}),
        E({is_map, '$6'}), E({is_binary, '$4'}), E({is_binary, '$3'}), E({is_bitstring, '$4'}), E({is_bitstring, '$3'}),
        E({is_boolean, true}), E({is_boolean, '$3'}), E({is_function, '$3'}), E({is_function, '$3', 1}),
        E({is_function, '$3', -1}), E({is_function, '$3', a}), E({is_function, '$3', 100000000000000000000}),
        E({is_record, '$6', a, 2}), E({is_record, '$6', b, 2}), E({is_record, '$6', a, 3}), E({is_record, '$1', a, 2}),
        E({is_record, '$6', 1, 2}), E({is_record, '$6', a, b}), E({is_record, '$6', a, 1.0}),
        E({abs, '$1'}), E({abs, -5}), E({abs, '$2'}), E({abs, -2.5}), E({abs, '$3'}), E({abs, -576460752303423488}),
        E({abs, -100000000000000000000}), E({element, 1, '$6'}), E({element, 2, '$6'}), E({element, 3, '$6'}),
        E({element, 0, '$6'}), E({element, a, '$6'}), E({element, 1, '$5'}), E({element, 1.0, '$6'}),
        E({hd, '$5'}), E({hd, []}), E({hd, '$1'}), E({tl, '$5'}), E({tl, [a]}), E({tl, []}), E({tl, [a | b]}),
        E({length, '$5'}), E({length, []}), E({length, [a | b]}), E({length, '$1'}), E({max, '$1', '$2'}),
        E({max, '$2', '$1'}), E({max, 1, 1.0}), E({max, 1.0, 1}), E({min, '$1', '$2'}), E({min, 1, 1.0}),
        E({min, 1.0, 1}), E({max, a, {}}), E({min, a, {}}), E({node}), E({node, {self}}), E({node, '$1'}),
        E({round, 2.5}), E({round, -2.5}), E({round, 3.4}), E({round, '$1'}), E({round, '$3'}), E({round, 1.0e30}),
        E({trunc, 2.7}), E({trunc, -2.7}), E({trunc, 1.0e30}), E({floor, -2.5}), E({floor, 2.5}), E({ceil, 2.5}),
        E({ceil, -2.5}), E({ceil, '$1'}), E({float, '$1'}), E({float, '$2'}), E({float, '$3'}),
        E({float, 100000000000000000000}), E({size, '$6'}), E({size, '$4'}), E({size, <<1:3>>}), E({size, '$1'}),
        E({size, '$5'}), E({map_size, '$7'}), E({map_size, '$6'}), E({map_get, k, '$7'}), E({map_get, z, '$7'}),
        E({map_get, k, '$6'}), E({is_map_key, k, '$7'}), E({is_map_key, z, '$7'}), E({is_map_key, k, '$6'}),
        E({bit_size, '$4'}), E({bit_size, <<1:3>>}), E({bit_size, '$1'}), E({byte_size, '$4'}), E({byte_size, <<1:3>>}),
        E({byte_size, '$3'}), E({tuple_size, '$6'}), E({tuple_size, '$4'}), E({binary_part, '$4', 1, 2}),
        E({binary_part, '$4', 3, -2}), E({binary_part, '$4', 0, 0}), E({binary_part, '$4', 1, 5}),
        E({binary_part, '$4', -1, 1}), E({binary_part, '$4', 1, -2}), E({binary_part, '$4', a, 1}),
        E({binary_part, '$3', 1, 1}), E({binary_part, '$4', {{1, 2}}}), E({binary_part, '$4', {{1, 5}}}),
        E({binary_part, '$4', 1}), E({binary_part, '$4', {{1}}}), E({binary_part, <<1:3>>, 0, 0}),
        E({'+', '$1'}), E({'+', '$3'}), E({'-', '$1'}), E({'-', '$2'}), E({'-', '$3'}), E({'+', '$1', '$2'}),
        E({'+', '$1', '$1'}), E({'+', '$1', '$3'}), E({'-', '$1', '$2'}), E({'-', 5, 7}), E({'*', '$1', '$2'}),
        E({'*', 100000000000, 100000000000}), E({'*', 100000000000000000000, 1.5}), E({'+', 1.0e308, 1.0e308}),
        E({'*', 1.0e308, 10}), E({'/', '$1', '$2'}), E({'/', 1, 0}), E({'/', 1, 0.0}), E({'/', 4, 2}), E({'/', '$1', '$3'}),
        E({'/', 100000000000000000000, 3}), E({div, 7, 2}), E({div, -7, 2}), E({div, 7, 0}), E({div, 7, 2.0}),
        E({div, 100000000000000000000, 7}), E({rem, 7, 2}), E({rem, -7, 2}), E({rem, 7, -2}), E({rem, 7, 0}),
        E({rem, 7.0, 2}), E({band, 12, 10}), E({bor, 12, 10}), E({bxor, 12, 10}), E({band, -1, 255}),
        E({bor, -8, 3}), E({bxor, -1, 5}), E({band, 1, 1.0}), E({band, 100000000000000000000, 255}),
        E({bnot, 5}), E({bnot, -5}), E({bnot, 5.0}), E({bnot, 100000000000000000000}), E({bsl, 1, 10}),
        E({bsl, 1, 100}), E({bsl, -1, 10}), E({bsl, 1, -1}), E({bsr, 1024, 3}), E({bsr, -1024, 3}), E({bsr, -1, 100}),
        E({bsr, 1, -3}), E({bsl, 1, a}), E({bsl, 1.0, 2}), E({bsl, 1, 100000000000000000000}),
        E({bsr, 1, 100000000000000000000}), E({bsr, -1, 100000000000000000000}), E({bsl, 0, 100000000000000000000}),
        E({bsl, 1, 1000000000}), E({bsr, 1, -1000000000}),
        E({'>', '$1', '$2'}), E({'>', '$2', '$1'}), E({'>=', '$1', 1}), E({'<', '$1', '$2'}), E({'=<', '$1', 1.0}),
        E({'==', '$1', 1.0}), E({'=:=', '$1', 1.0}), E({'/=', '$1', 1.0}), E({'=/=', '$1', 1.0}),
        E({'==', {{1, 2}}, {{1.0, 2}}}), E({'=:=', {{1, 2}}, {{1.0, 2}}}), E({'<', a, 1}), E({'<', {}, a}),
        E({'<', [], {}}), E({'<', [1], []}), E({'<', <<1>>, [1]}), E({'<', #{}, {}}), E({'<', #{a => 1}, #{b => 0}}),
        E({'<', #{a => 1}, #{a => 2}}), E({'<', <<1, 2>>, <<1, 3>>}), E({'<', <<1:3>>, <<1>>}),
        E({'==', <<1:3>>, <<1:3>>}), E({'<', {self}, {self}}), E({'=:=', {self}, {self}}),
        E({'>', 100000000000000000000, 1.0e19}), E({'<', 9007199254740993, 9007199254740992.0}),
        E({'==', 9007199254740993, 9007199254740992.0}), E({'=:=', 100000000000000000000, 100000000000000000000}),
        E({'<', [a, b], [a, c]}), E({'<', [a | b], [a | c]}), E({'<', [a], [a, b]}),
        E({'not', true}), E({'not', false}), E({'not', '$1'}), E({'xor', true, false}), E({'xor', true, true}),
        E({'xor', true, '$1'}), E({'xor', '$1', true}),
        E({'and', true, false}), E({'and', true, true}), E({'and', true, '$1'}), E({'and', '$1', false}),
        E({'or', false, false}), E({'or', true, '$1'}), E({'or', '$1', true}), E({'and', true}), E({'or', false}),
        E({'andalso', false, '$1'}), E({'andalso', true, '$1'}), E({'andalso', '$1', true}), E({'andalso', true, true, 5}),
        E({'andalso', true, false, '$1'}), E({'andalso', '$1'}), E({'andthen', true, 7}),
        E({'orelse', true, '$1'}), E({'orelse', false, '$1'}), E({'orelse', '$1', true}), E({'orelse', false, false, 5}),
        E({'orelse', false, true, '$1'}), E({'orelse', '$1'}),
        E({get_tcw}), E({set_tcw, 5}), E({set_tcw_fake, 5}),
        E({const, {a, '$1'}}), E({const, '$1'}), E({const, [{foo}]}), E({{{const, a}, '$1', {{b}}}}), E({{}}), E({{{}}}),
        E(['$1', '$2' | '$3']), E(['$1', {const, x}]), E(#{'$3' => '$1', {const, k} => '$2'}), E(#{}),
        E(#{'$3' => '$1', '$3' => '$2'}), E(#{{const, a} => 1, a => 2}),
        E({element, 1, {element, 6, {const, {a, b}}}}), E('$_'), E('$$'), E({{'$_', '$$'}})
    ]),
    Run(guards, [
        G({'>', '$1', 0}), G({'>', '$1', 5}), G({is_atom, '$1'}), G({is_atom, '$3'}), G({'andalso', {is_atom, '$3'}, {'>', '$1', 0}}),
        G({'orelse', {is_atom, '$1'}, {'<', '$1', 5}}), G({'and', true, 5}), G({'andalso', true, 5}), G(true), G(false),
        G(abc), G('$1'), G({'+', '$1', a}), G({element, 9, '$6'}), G({'not', {is_atom, '$1'}}),
        {Obj, [{Head, [{'>', '$1', 5}], [first]}, {Head, [{'<', '$1', 5}], [second]}], table},
        {Obj, [{Head, [{'>', '$1', 5}, {foo}], [first]}], table},
        {Obj, [{Head, [true, true], [a, b, c]}], table},
        {Obj, [{Head, [], [{'+', '$1', a}, '$1']}], table}
    ]),
    %% Trace: flags, messages and results
    Run(trace_ok, [
        Tr([{['$1', '$2', '$3'], [], []}]), Tr([{['$1', '$2'], [], []}]), Tr([{['$1', '$2' | '_'], [], []}]),
        Tr([{['$1', '$2', '$3', '$4' | '_'], [], []}]), Tr([{'$1', [], [{message, '$1'}]}]),
        Tr([{'_', [], [{message, '$_'}]}]), Tr([{['$1' | '_'], [], [{message, '$_'}]}]),
        Tr([{'$1', [{is_list, '$1'}, {'==', {length, '$1'}, 3}], [{message, '$$'}]}]),
        Tr([{['$1', '$2', '$3'], [{is_atom, '$1'}], [{return_trace}]}]), Tr([{['$1', '$2', '$3'], [], [{exception_trace}]}]),
        Tr([{['$1', '$2', '$3'], [], [{return_trace}, {exception_trace}]}]),
        Tr([{['$1', '$2', '$3'], [], [{exception_trace}, {return_trace}]}]), Tr([{['$1', '$2', '$3'], [], [{message, false}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, true}]}]), Tr([{['$1', '$2', '$3'], [], [{message, {foo, '$1'}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {{foo, '$1'}}}]}]), Tr([{['$1', '$2', '$3'], [], [{message, a}, {message, b}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, a}, {foo, 1}]}]), Tr([{['$1', '$2', '$3'], [], [{message, {self}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {caller}}]}]), Tr([{['$1', '$2', '$3'], [], [{message, {caller_line}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{silent, true}]}]), Tr([{['$1', '$2', '$3'], [], [{silent, false}, {message, x}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {get_tcw}}]}]), Tr([{['$1', '$2', '$3'], [], [{message, {set_tcw, 5}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_tcw, a}}]}]), Tr([{['$1', '$2', '$3'], [], [{message, {set_tcw, -1}}]}]),
        Tr([{['$1', '$2', '$3'], [{get_tcw}], [{message, x}]}]), Tr([{['$1', '$2', '$3'], [{'==', {get_tcw}, 0}], [{message, x}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {is_seq_trace}}]}]), Tr([{['$1', '$2', '$3'], [{is_seq_trace}], [{message, x}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {get_seq_token}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_seq_token, label, 1}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_seq_token, serial, 1}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_seq_token, send, true}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_seq_token, spawn, true}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_seq_token, bogus, true}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {set_seq_token, 1, true}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{display, '$1'}, {message, ok}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {'+', '$2', 1}}]}]),
        Tr([{['$1', '$2', '$3'], [], [{message, {'+', '$1', 1}}]}]), Tr([{['$1', '$2', '$3'], [], [{'+', '$1', 1}]}]),
        Tr([{['$1', '$1', '$3'], [], [{message, dup}]}, {['$1', '_', '$3'], [], [{message, other}]}]),
        Tr([{['b' | '_'], [], [{message, first}]}, {[a | '_'], [], [{message, second}]}]),
        Tr([{[], [], [{message, none}]}, {['$1', '$2', '$3'], [], [{message, three}]}]),
        {[], [{[], [], [{message, none}]}], trace}, {[], [{['$1'], [], [{message, one}]}], trace},
        {[], [{'$1', [], [{message, '$1'}]}], trace}, {[], [{'_', [], [{message, '$_'}]}], trace},
        {[a | b], [{['$1'], [], [{message, '$1'}]}], trace}, {[a, b | c], [{['$1', '$2'], [], [{message, '$$'}]}], trace},
        {[1, 2.0, <<"x">>], [{[1, 2.0, <<"x">>], [], [{message, exact}]}], trace},
        {[#{a => 1}], [{[#{a => '$1'}], [], [{message, '$1'}]}], trace},
        {[{1, 2}], [{[{'$1', '$2'}], [{'>', '$2', '$1'}], [{message, {{'$2', '$1'}}}]}], trace},
        {[{1, 2}], [{[{'$1', '$2'}], [{'>', '$1', '$2'}], [{message, yes}]}, {'_', [], [{message, no}]}], trace}
    ]),
    %% Sparse and large variable numbers renumber the whole spec, in messages and in results
    Run(sparse, [
        {value, [{'$25', [], [{const, '$4294967296'}]}], table}, {value, [{'$24', [], [{const, '$4294967296'}]}], table},
        {[value], [{['$25'], [], [{message, {const, '$4294967296'}}]}], trace},
        {value, [{'$25', [{is_integer, '$99'}], []}], table},
        {[value], [{['$25'], [{is_integer, '$99'}], []}], trace},
        {[value], [{['$25'], [{'$25', {const, '$4294967296'}}], []}], trace},
        {value, [{'$25', [], [{const, {'$4294967296', ['$025', '$2147483648'], #{'$4294967296' => '$25'}}}]}], table},
        {[#{{key, '$25'} => value}], [{[#{{key, '$25'} => '$0'}], [], [{message, {{'$0', {const, '$4294967296'}}}}]}], trace},
        {[#{{key, '$1'} => value}], [{[#{{key, '$25'} => '$99'}], [], [{message, {const, '$4294967296'}}]}], trace},
        {value, [{'$999', [], [{{'$999', {const, [list_to_atom("$" ++ integer_to_list(N)) || N <- lists:seq(0, 30)]}}}]}], table},
        {value, [{'$25', [{is_atom, '$7'}], [true]}], table}, {value, [{'$25', [], [{foo, '$7'}]}], table},
        {value, [{{'$25', '$1', '$25'}, [], ['$1']}], table}, {{a, b, a}, [{{'$25', '$1', '$25'}, [], ['$$']}], table},
        {{a, b, a}, [{{'$25', '$1', '$25'}, [], ['$$', '$1', '$25']}], table}
    ]),
    %% ets:test_ms/2 and the other ways to call the function
    Spec = [{{'$1', '$2'}, [{'>', '$1', 0}], ['$2']}],
    Pr(ets_test_ms, [ets:test_ms({1, x}, Spec), ets:test_ms({0, x}, Spec), ets:test_ms({1, x}, [{a, b}])]),
    Pr(apply_forms, [apply(erlang, match_spec_test, [{1, x}, Spec, table]),
                     (fun erlang:match_spec_test/3)({1, x}, Spec, table),
                     erlang:apply(fun erlang:match_spec_test/3, [{1, x}, Spec, table]),
                     try apply(erlang, match_spec_test, [{1, x}, Spec]) catch C:R -> {C, R} end]),
    halt(0).

test(Against, Spec, Type) ->
    try
        case erlang:match_spec_test(Against, Spec, Type) of
            {error, Diags} when is_list(Diags) -> {error, [diag(D) || D <- Diags]};
            Other -> pids(Other)
        end
    catch
        Class:Reason -> {Class, Reason}
    end.

diag({Severity, Text}) when is_list(Text) -> {Severity, list_to_binary(Text)};
diag(Other) -> Other.

%% A pid, and nothing else about it, is the same in both runtimes.
pids({ok, Value, Flags, Diags}) when Value =:= self() -> {ok, self_pid, Flags, Diags};
pids(Other) -> Other.
"##;

fn write_probe_escript() -> TempFile {
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("match-spec-test", ".escript", src)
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

/// Compares the two runtimes probe by probe, so a failure names every divergent row.
fn assert_same(otp: &str, dream: &str) {
    let (otp_lines, dream_lines): (Vec<&str>, Vec<&str>) = (otp.lines().collect(), dream.lines().collect());
    let mut diverged = Vec::new();
    for (i, o) in otp_lines.iter().enumerate() {
        match dream_lines.get(i) {
            Some(d) if d == o => {}
            Some(d) => diverged.push(format!("OTP:   {o}\nDREAM: {d}")),
            None => diverged.push(format!("OTP:   {o}\nDREAM: <missing>")),
        }
    }
    assert!(
        diverged.is_empty() && otp_lines.len() == dream_lines.len(),
        "DREAM match_spec_test diverged from OTP-29 on {} of {} probes:\n{}",
        diverged.len(),
        otp_lines.len(),
        diverged.join("\n\n")
    );
}

#[test]
fn match_spec_test_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_match_spec_test_diff requires mise OTP 29.0.5");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: the oracle ran the whole battery and exercised every outcome.
    assert!(
        otp.contains("shape_001={error,[{error,<<\"Match programs are not in a list.\">>}]}\n")
            && otp.contains("table_ok_001={ok,x,[],[]}\n")
            && otp.contains("apply_forms=")
            && otp.contains("sparse_001="),
        "OTP sanity: the probe battery did not run; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);
    assert_same(&otp, &dream);
}
