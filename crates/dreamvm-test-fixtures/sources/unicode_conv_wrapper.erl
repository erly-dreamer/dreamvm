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

-export([ctb2/2, ctb3/3, ctl2/2, ctl1/1, ctb1/1]).

ctb1(Data) -> unicode:characters_to_binary(Data).
ctl1(Data) -> unicode:characters_to_list(Data).
ctb2(Data, In) -> unicode:characters_to_binary(Data, In).
ctl2(Data, In) -> unicode:characters_to_list(Data, In).
ctb3(Data, In, Out) -> unicode:characters_to_binary(Data, In, Out).
