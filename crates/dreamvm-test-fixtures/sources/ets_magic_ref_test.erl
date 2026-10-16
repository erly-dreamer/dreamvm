%% ets_magic_ref_test: N5 magic-reference conformance fixture.
%%
%% OTP 27+ (N5 in ADR 0013): unnamed table tids are references, not integers.
%% Compiled match-specs from ets:match_spec_compile/1 are also references.
%%
%% run/0 exercises the observable BEAM-compat contract:
%%   - is_reference(Tid) =:= true  for an unnamed table
%%   - is_integer(Tid) =:= false   for an unnamed table
%%   - Tid is usable for insert/lookup/member/delete (round-trip)
%%   - is_reference(CompiledMS) =:= true
%%   - ets:is_compiled_ms(CompiledMS) =:= true
%%   - CompiledMS runs correctly through ets:match_spec_run/2
%%
%% Returns `pass` on success; crashes with a badmatch otherwise.
%%
%% Differential oracle: OTP 29.0.5 (mise-pinned).
-module(ets_magic_ref_test).
-export([run/0, float_conversions/0]).

run() ->
    %% --- unnamed tid is a reference ---
    Tid = ets:new(t, [set, public]),
    true  = is_reference(Tid),
    false = is_integer(Tid),

    %% --- ref tid is usable for every standard ets op ---
    ets:insert(Tid, {key, value}),
    [{key, value}] = ets:lookup(Tid, key),
    true = ets:member(Tid, key),
    false = ets:member(Tid, nosuchkey),
    false = ets:is_compiled_ms(Tid),
    false = ets:is_compiled_ms(make_ref()),
    ets:insert(Tid, {key2, 42}),
    2 = ets:info(Tid, size),
    ets:delete_object(Tid, {key, value}),
    1 = ets:info(Tid, size),
    ets:delete(Tid),

    %% --- compiled match-spec is a reference ---
    MS = ets:match_spec_compile([{'_', [], [true]}]),
    true = is_reference(MS),
    true = ets:is_compiled_ms(MS),
    false = ets:is_compiled_ms(not_a_compiled_ms),
    false = ets:is_compiled_ms([{'_', [], [true]}]),

    %% --- compiled match-spec round-trip via match_spec_run/2 ---
    List = [1, 2, 3],
    [true, true, true] = ets:match_spec_run(List, MS),
    Copy = binary_to_term(term_to_binary(MS)),
    true = MS =:= Copy,
    true = ets:is_compiled_ms(Copy),
    [true, true, true] = ets:match_spec_run(List, Copy),

    %% The internal runner preserves an arbitrary accumulator as the tail.
    tail_atom = ets:match_spec_run_r([], MS, tail_atom),
    FalseMS = ets:match_spec_compile([{'_', [], [false]}]),
    NilMS = ets:match_spec_compile([{'_', [], [[]]}]),
    [false|tail_atom] = ets:match_spec_run_r([one], FalseMS, tail_atom),
    [[]|tail_atom] = ets:match_spec_run_r([one], NilMS, tail_atom),
    Acc = {tail, [1,2]},
    R = ets:match_spec_run_r([one], FalseMS, Acc),
    true = erts_debug:same(Acc, tl(R)),
    true = try ets:match_spec_run_r([one|bad_tail], MS, tail_atom) of
        _ -> false
    catch error:badarg -> true end,

    pass.

%% Compiled match specs must retain exact integer results at the i64 edge.
float_conversions() ->
    Edge = 1 bsl 63,
    Inputs = [float(Edge - 1024), float(Edge), float(Edge + 2048),
              float(-Edge), float(-Edge - 2048),
              -1.5, -0.5, 0.5, 1.5, 7],
    [{Op, ets:match_spec_run(Inputs,
              ets:match_spec_compile([{'$1', [], [{Op, '$1'}]}]))}
     || Op <- [round, ceil, floor, trunc]].
