%% subsys_etf: ETF round-trip and codec phase controls for the perf rig.
%%
%% `run/1` encodes, decodes, and checks equality each iteration, returning the
%% ETF binary size plus the final iteration's crc32 (identical every pass for
%% the fixed term) as a byte-level differential anchor. `encode_only/1` and
%% `decode_only/1` use the same nested term to separate the codec phases; the
%% full round-trip remains the fidelity oracle.
-module(subsys_etf).
-export([run/1, encode_only/1, decode_only/1]).

run(Iters) ->
    Term = build_term(),
    Bin = term_to_binary(Term),
    {Crc, true} = loop(Iters, Term, {0, true}),
    {byte_size(Bin), Crc, true}.

loop(0, _Term, Acc) ->
    Acc;
loop(N, Term, {_Crc, OkAcc}) ->
    Bin = term_to_binary(Term),
    Back = binary_to_term(Bin),
    Ok = OkAcc andalso (Back =:= Term),
    loop(N - 1, Term, {erlang:crc32(Bin), Ok}).

encode_only(Iters) ->
    {_Size, _Done, true} = Result = encode_loop(Iters, build_term(), 0, 0, true),
    Result.

encode_loop(0, _Term, Size, Done, PrefixOk) ->
    {Size, Done, PrefixOk};
encode_loop(N, Term, _Size, Done, PrefixOkAcc) ->
    Bin = term_to_binary(Term),
    PrefixOk = case Bin of
        <<131, _/binary>> -> true;
        _ -> false
    end,
    encode_loop(N - 1, Term, byte_size(Bin), Done + 1,
                PrefixOkAcc andalso PrefixOk).

decode_only(Iters) ->
    Term = build_term(),
    Bin = term_to_binary(Term),
    {_Size, _Done, true} = Result = decode_loop(Iters, Bin, 0, true),
    Result.

decode_loop(0, Bin, Done, ShapeOk) ->
    {byte_size(Bin), Done, ShapeOk};
decode_loop(N, Bin, Done, ShapeOkAcc) ->
    Decoded = binary_to_term(Bin),
    ShapeOk = case Decoded of
        [_First, _Second] -> true;
        _ -> false
    end,
    decode_loop(N - 1, Bin, Done + 1, ShapeOkAcc andalso ShapeOk).

%% A term built only from ETF shapes whose byte encoding is deterministic
%% across conforming VMs. It uses deep proper lists, a large proplist (list of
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
