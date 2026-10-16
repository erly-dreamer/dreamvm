%% Fairness oracle: `erlang:length/1` over a list too long for one slot.
%%
%% WHY THIS EXISTS: `length/1` is the one guard BIF that is not constant-time.
%% OTP slices it (`erts_trapping_length_1` walks at most
%% `ERTS_BIF_REDS_LEFT(p) * 16` cons cells per activation, then reschedules),
%% so a `length/1` on a multi-million-cell list never occupies a scheduler for
%% more than one slot. DREAM walked the whole spine in one uninterrupted native
%% body, which stalled every other process on that scheduler for as long as the
%% walk took. `crates/dreamvm-sched/tests/length_fairness.rs` drives this
%% fixture on a real `Scheduler` and asserts the co-runner exits while the
%% measuring process is still mid-walk.
%%
%% `measure/1` takes the list as an argument rather than building it, so the
%% process does nothing but the `length/1` call: every slot boundary it crosses
%% is a `length/1` slice boundary and not list construction. The compiler emits
%% this as `gc_bif length` -- the opcode path, not `call_ext` -- which is the
%% whole point: the yielding-continuation seam previously only reached a BIF
%% dispatched through `call_ext`.
%%
%% `improper/1` is the same call against a list whose final tail is not `[]`.
%% OTP raises `badarg` however many cells it already counted, and names the
%% ORIGINAL list in the top stack frame (`reg[live+2]` in `i_length`), so a
%% partial walk that traps first must still reach the same exception.
%%
%% `guarded/1` calls `length/1` from a GUARD, which is the only shape the
%% compiler gives the `gc_bif` a non-zero fail label: a `badarg` there branches
%% to the next clause instead of raising. Verified against the pinned OTP:
%% `guarded/1` answers `other` for an improper list of any length.
%%
%% `tick/1` is a short self-recursive countdown co-runner: a genuine
%% `.beam`-shaped process that exits normally after N calls. Its exit is the
%% observable "the other process made progress" signal.
-module(fairness_length).
-export([measure/1, measure_iolist/1, improper/1, guarded/1, tick/1]).

measure(List) -> length(List).

%% Supplied byte-list input isolates the Size continuation from construction.
measure_iolist(List) -> iolist_size(List).

improper(List) ->
    try
        length(List)
    catch
        error:badarg -> badarg
    end.

guarded(List) when length(List) > 3 -> big;
guarded(_) -> other.

tick(0) -> done;
tick(N) when is_integer(N), N > 0 -> tick(N - 1).
