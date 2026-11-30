%% bs_init_writable + private_append performance fixture.
%%
%% The OTP compiler emits `bs_init_writable` + `bs_create_bin` with
%% `private_append` for the `build/1` function below: the accumulator starts
%% as a fresh empty binary (not an argument), so the compiler can prove
%% single-ownership and mark it `private_append` rather than `append`.
%%
%% This fixture exercises the buffer-coalescing fast path in DREAM:
%%   - `bs_init_writable(256)` pre-allocates a 256-byte Vec.
%%   - Each `bs_create_bin` with `private_append` TAKES the Vec from the
%%     register (O(1), no copy) and extends it in-place.
%%   - Result: O(total_size) instead of the O(N^2) clone-per-iteration path.
%%
%% Verified against OTP 28.3 (erl -noshell):
%%   1> writable_binary:build(5).
%%   <<0,1,2,3,4>>
%%   2> writable_binary:build(0).
%%   <<>>
%%   3> writable_binary:build(1).
%%   <<0>>
%%   4> writable_binary:greet(<<"world">>).
%%   <<"hello, world">>
%%
%% OTP source: erts/emulator/beam/emu/bs_instrs.tab:285
%% (erts_bs_init_writable); beam_ssa_codegen.erl (private_append path).
-module(writable_binary).

-export([build/1, build_collect/1, greet/1]).

%% Build a binary <<0, 1, 2, ..., N-1>> using the writable-binary optimization.
%%
%% The `erlc -S` output for this function (verified against OTP 28.3):
%%   {move,{integer,256},{x,0}}.
%%   bs_init_writable.
%%   ...
%%   {bs_create_bin,{f,0},...,{list,[{atom,private_append},...]}}.
build(N) when is_integer(N), N >= 0 ->
    build(N, 0, <<>>).

build(Max, Max, Acc) ->
    Acc;
build(Max, I, Acc) ->
    build(Max, I + 1, <<Acc/binary, I:8>>).

%% Append a suffix to a prefix using the shared-append path (no bs_init_writable).
%% Exercises the regular (non-private) `append` segment.
greet(Name) ->
    <<"hello, ", Name/binary>>.

%% Keep the completed binary live across a confirmed explicit major collection.
%% The collection count is VM-wide, so only its change across that collection
%% belongs to this call.
build_collect(N) ->
    Binary = build(N),
    {Before, _, 0} = erlang:statistics(garbage_collection),
    true = erlang:garbage_collect(),
    {After, _, 0} = erlang:statistics(garbage_collection),
    {After - Before, Binary}.
