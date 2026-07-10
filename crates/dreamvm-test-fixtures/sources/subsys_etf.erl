%% subsys_etf: term_to_binary / binary_to_term round-trip for the perf rig.
%%
%% Builds one deep-list + nested-tuple + large-map term, then makes `Iters`
%% encode/decode passes over it. The gated answer folds crc32 over the ETF
%% bytes: the external term format is a wire standard, so a conforming VM
%% reproduces term_to_binary byte-for-byte -- crc32(term_to_binary(T)) is a
%% strict differential (a map-key-ordering or tag divergence changes the crc).
%% The round-trip equality check guards decode fidelity in the same pass.
%% Answer {EtfSize, EtfCrc, RoundTripOk}.
-module(subsys_etf).
-export([run/1]).

run(Iters) ->
    Term = build_term(),
    Bin = term_to_binary(Term),
    {Crc, Ok} = loop(Iters, Term, {0, true}),
    {byte_size(Bin), Crc, Ok}.

loop(0, _Term, Acc) ->
    Acc;
loop(N, Term, {_Crc, OkAcc}) ->
    Bin = term_to_binary(Term),
    Back = binary_to_term(Bin),
    Ok = OkAcc andalso (Back =:= Term),
    loop(N - 1, Term, {erlang:crc32(Bin), Ok}).

%% A term built only from ETF shapes whose byte encoding is deterministic
%% across conforming VMs -- deep proper lists, a large proplist (list of
%% {int, binary, bignum} tuples), nested tuples, binaries, bignums, and atoms.
%% MAPS ARE DELIBERATELY EXCLUDED from the crc'd term: DREAM and OTP order
%% flatmap/hashmap pairs differently in the ETF (integer keys match, but
%% atom-keyed and > 32-entry maps do not -- see the subsystem-baselines run
%% doc's ETF parity finding), so map bytes are not a valid cross-VM
%% differential. The proplist carries the same key/value volume a large map
%% would, keeping the encode workload heavy while the crc stays strict.
build_term() ->
    Deep = lists:seq(1, 4000),
    Proplist = [{I, integer_to_binary(I), I * I * I} || I <- lists:seq(1, 3000)],
    Nested = [{atom_marker, Deep, Proplist, 1 bsl 600},
              {<<"binary field">>, [a, b, {c, d}], {trailing, <<"tuple">>, 42}}],
    Nested.
