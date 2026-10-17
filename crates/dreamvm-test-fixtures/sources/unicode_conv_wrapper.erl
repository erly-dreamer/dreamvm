%% Thin CallExt wrapper around the `unicode:` chardata-conversion surface.
%%
%% The differential test (`crates/dreamvm/tests/unicode_conversion_oracle.rs`)
%% drives these exports so the conversions dispatch through the *production*
%% CallExt path -- where DREAM's native `unicode:characters_to_binary/{2,3}` and
%% `characters_to_list/2` BIFs shadow the loaded `unicode.beam`. Entering the
%% loaded `unicode.beam` body directly (via `run_scheduled` on `unicode:...`)
%% would bypass that shadowing and hit the module's `nif_error(undef)` stubs, so
%% a wrapper module is required to exercise the real dispatch.
%%
%% Mirrors the C BIF gate: the native BIFs handle utf8/unicode/latin1, and
%% UTF-16 / UTF-32 encodings fall through to the loaded `unicode.beam`'s
%% pure-Erlang `characters_to_binary_int` (erl_unicode.c `BIF_TRAP2`).
-module(unicode_conv_wrapper).

-export([ctb2/2, ctb2_loop/4, ctb3/3, ctl2/2, ctl1/1, ctb1/1]).

ctb1(Data) -> unicode:characters_to_binary(Data).
ctl1(Data) -> unicode:characters_to_list(Data).
ctb2(Data, In) -> unicode:characters_to_binary(Data, In).
ctl2(Data, In) -> unicode:characters_to_list(Data, In).
ctb3(Data, In, Out) -> unicode:characters_to_binary(Data, In, Out).

%% Maintainer fixed-work consumer: one wrapper call enters a bounded BEAM loop,
%% but every iteration still reaches the real native conversion through
%% CallExt and compares the complete returned binary with the supplied golden.
ctb2_loop(Data, In, Expected, Iterations)
  when is_binary(Expected), is_integer(Iterations), Iterations > 0 ->
    ctb2_loop_n(Data, In, Expected, Iterations, 0, Expected);
ctb2_loop(_Data, _In, _Expected, _Iterations) ->
    erlang:error(badarg).

ctb2_loop_n(_Data, _In, _Expected, 0, Completed, LastActual) ->
    {Completed, LastActual};
ctb2_loop_n(Data, In, Expected, Remaining, Completed, _LastActual) ->
    Actual = unicode:characters_to_binary(Data, In),
    case Actual =:= Expected of
        true ->
            ctb2_loop_n(Data, In, Expected, Remaining - 1, Completed + 1, Actual);
        false ->
            erlang:error({unicode_conv_wrapper, expected, Expected, got, Actual})
    end.
