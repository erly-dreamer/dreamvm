%% Saved-head cons recursion for the JIT recursion-mode Y-register support.
%%
%% `copy/1` saves the list head H in a Y slot across the recursive `copy(T)`
%% call, then re-conses `[H | copy(T)]`. That is exactly sieve's saved-P shape
%% minus the list-comprehension helper: it forces
%%   get_list {x,0},{y,0},{x,0}   (head written to a Y slot)
%%   put_list {y,0},{x,0},{x,0}   (head read from a Y slot)
%% inside native non-tail recursion, so it exercises the Y-register get_list /
%% put_list codegen (and the deep-recursion unwind/reconstruct that spills the
%% saved Y frame) without the call-out increment.
-module(rec_saved_y).
-export([copy/1]).

copy([]) -> [];
copy([H | T]) -> [H | copy(T)].
