%% Exercises the BigInt ETF-literal path in the IR loader.
%%
%% A tuple of two bignums is too large to fit in inline integer operands,
%% so the OTP compiler emits the whole tuple into the LitT chunk as an
%% ETF term containing SMALL_BIG_EXT / LARGE_BIG_EXT entries. Loading this
%% module forces `erly_etf_term_to_dream_term` to decode an `E::BigInt`,
%% which is the path under test.
-module(bignum_literal).
-export([pair/0, call_pair/0]).

%% Compound literal -> lands in LitT as a tuple of two bignums.
%%
%% A standalone `1 bsl 100` return would instead be emitted as an inline
%% wide-integer operand, which erly-beam-disasm decodes as Operand::BigInteger --
%% a separate decode concern from the LitT ETF-literal path under test here.
pair() -> {1 bsl 100, -(1 bsl 200)}.

%% Bytecode wrapper for generated-release AOT certification. The wrapper stays
%% interpreted and reaches the retained pair/0 entry through a local call.
call_pair() ->
    pair().
