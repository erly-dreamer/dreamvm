%% The cross-module leaf callee for the Gate-2 A1 recursion-call-out regression
%% (see jit_recursion_callout_ext.erl and
%% crates/dreamvm/tests/jit_recursion_callout_ext_slot.rs).
%%
%% `combine/2` is a trivial 2-arg cross-module callee. The paired fixture's
%% recursion SCC reaches it through a call-out whose ext-call argument staging
%% overwrites the call-out's own input register -- the shape that silently
%% miscompiled `inet_dns` (`hexstr/1` -> `io_lib:format("~2.16.0b", [X])`) when
%% such a call-out was admitted as native recursion. DREAM now keeps an
%% ext-calling recursion call-out on the interpreter, so the result must match
%% the interpreter exactly.
-module(jit_recursion_callout_leaf).
-export([combine/2]).

combine(Tag, A) -> {Tag, A}.
