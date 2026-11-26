%% Differential-oracle corpus (core) for erly-beam.
%%
%% Exercises the operand-shape decisions the oracle must confirm:
%%   - external calls / bifs / gc_bifs        -> ExtFunc resolution
%%   - case over atoms/integers               -> select_val (z=1 list)
%%   - case over tuples                        -> select_tuple_arity (z=1 list)
%%   - map literal / update / match           -> put_map_assoc / put_map_exact
%%                                               / get_map_elements (trailing
%%                                               z=1 lists)
%%   - binary construction with a literal      -> one fused bs_create_bin
%%                                               carrying the string as an
%%                                               inline {string,...} operand
%%   - binary matching                         -> bs_match
%%   - fun capturing a free var                -> make_fun3 + Lambda resolution
%%   - calling the fun                         -> call_fun2
%%   - float literal + float arithmetic        -> z=0 float and/or fp registers
%%
%% Committed beam was compiled with OTP 28 (compiler 9.0.4) and
%% +debug_info so a Line chunk is present:
%%   erlc +debug_info -o tests/fixtures tests/fixtures/disasm_corpus_core.erl
%% The resulting disasm_corpus_core.beam is committed.
-module(disasm_corpus_core).

-export([
    ext_calls/1,
    classify_atoms/1,
    classify_ints/1,
    classify_tuple/1,
    make_map/2,
    update_map/1,
    match_map/1,
    build_bin/2,
    match_bin/1,
    capture/1,
    apply_twice/2,
    float_math/2
]).

%% External call + a gc_bif (length/1 is a gc_bif). The trailing
%% erlang:is_list/1 folds to {atom,true} inside the result tuple, so no
%% standalone bif survives codegen here.
ext_calls(L) ->
    N = length(L),
    R = lists:reverse(L),
    {N, R, erlang:is_list(R)}.

%% case over atoms -> select_val with a z=1 list.
classify_atoms(A) ->
    case A of
        red -> 1;
        green -> 2;
        blue -> 3;
        _ -> 0
    end.

%% case over integers -> select_val with a z=1 list.
classify_ints(N) ->
    case N of
        10 -> ten;
        20 -> twenty;
        30 -> thirty;
        _ -> other
    end.

%% case over tuples of distinct arity -> select_tuple_arity (z=1 list).
classify_tuple(T) ->
    case T of
        {a} -> one;
        {a, b} -> two;
        {a, b, c} -> three;
        _ -> none
    end.

%% map literal construction -> put_map_assoc (trailing z=1 list).
make_map(K, V) ->
    #{key => V, K => fixed, static => 1}.

%% map update with := (exact) -> put_map_exact.
update_map(M) ->
    M#{count := 0}.

%% map match + map field access -> is_map guard + get_map_elements;
%% the per-field test folds into get_map_elements' fail label, so no
%% standalone has_map_fields survives codegen here.
match_map(M) ->
    case M of
        #{name := Name, id := Id} -> {Name, Id};
        _ -> none
    end.

%% binary construction with a string literal segment -> one fused
%% bs_create_bin carrying the string as an inline {string,...} operand;
%% no separate bs_put_string / string-table reference survives codegen
%% here.
build_bin(X, S) when is_integer(X), is_binary(S) ->
    <<X/integer, S/binary, "lit-suffix">>.

%% binary matching -> bs_match / bs_start_match.
match_bin(<<Tag:8, Rest/binary>>) ->
    {Tag, Rest};
match_bin(_) ->
    none.

%% fun capturing a free var -> make_fun3 + Lambda. The fun escapes
%% (returned and applied through a variable) so the compiler cannot
%% inline it into a direct local call; that forces make_fun3 for the
%% closure and call_fun2 for the indirect application.
capture(Base) ->
    F = fun(X) -> X + Base end,
    apply_twice(F, Base).

apply_twice(F, Arg) ->
    F(Arg) + F(Arg + 1).

%% float literal + float arithmetic -> z=0 float and/or fp registers.
float_math(A, B) ->
    (A * 2.5) + (B / 1.5) - 0.25.
