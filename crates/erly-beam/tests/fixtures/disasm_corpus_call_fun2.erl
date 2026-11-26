%% Differential-oracle corpus for call_fun2 with a statically-known
%% lambda target.
%%
%% Exercises the call_fun2 opcode (op 178) where the Tag operand is a
%% lambda-table index (an integer) rather than {atom,safe}:
%%
%%   - call_fun2 {f,Label} form -> {call_fun2,{f,Label},Arity,Func}
%%     beam_disasm reshapes the integer index to {f,Label} via the
%%     lambda table lookup (beam_disasm.erl:845-854).
%%
%% When the compiler knows the closure target statically (the fun type
%% carries a concrete {Name,TotalArity}), beam_asm emits the lambda-
%% table index rather than {atom,safe} (beam_asm.erl:make_op/2 for
%% call_fun2 with {f,Lbl}).  The test/2 function below induces this:
%% adder/1 returns a fun whose type the compiler can track back to the
%% local closure, so the call site in test/2 gets the {f,Lbl} form.
%%
%% The committed beam was compiled with OTP 29 (compiler 10.0.1) and
%% +debug_info:
%%   erlc +debug_info -o tests/fixtures tests/fixtures/disasm_corpus_call_fun2.erl
%% The resulting disasm_corpus_call_fun2.beam is committed.
-module(disasm_corpus_call_fun2).

-export([test/2]).

%% adder/1 returns a closure whose type is precisely known at the
%% call_fun2 site in test/2, causing the compiler to emit the
%% integer-lambda-index (i.e. {f,Label}) form of call_fun2.
-spec adder(integer()) -> fun((integer()) -> integer()).
adder(Base) ->
    fun(X) -> X + Base end.

test(Base, X) ->
    F = adder(Base),
    F(X).
