%% Real-BEAM differential for the complete ETF BIF family and counters
%% MagicRef identity. The Rust oracle runs this same committed module on DREAM
%% and the mise-pinned OTP.
-module(counters_magic_ref_etf).
-export([
    run/0,
    expired_atomics/0,
    expired_write_concurrency/0,
    options/0,
    errors/0,
    encode1_call/1,
    encode1_tail/1,
    encode2_call/2,
    encode2_tail/2,
    decode1_call/1,
    decode1_tail/1,
    decode2_call/2,
    decode2_tail/2,
    cross_encoder/2,
    cross_decoder/1,
    encode_and_release/1,
    decode_expired/1,
    large_encode/2,
    large_decode/2,
    gc_requester/1,
    marker/0,
    wait/0
]).

run() ->
    {
        live([atomics]),
        live([write_concurrency]),
        call_forms()
    }.

expired_atomics() ->
    dead([atomics]).

expired_write_concurrency() ->
    dead([write_concurrency]).

live(Options) ->
    Ref = counters:new(1, Options),
    ok = counters:put(Ref, 1, 41),
    Encoded = term_to_binary(Ref),
    Alias = binary_to_term(Encoded),
    ok = counters:put(Alias, 1, 42),
    {
        Ref =:= Alias,
        counters:get(Ref, 1)
    }.

%% The pinned-OTP half uses the monitor to establish that the source process
%% has exited before decode. The DREAM oracle drives encode_and_release/1 and
%% decode_expired/1 as two explicit entries under the same VM for the same
%% lifecycle proof, without making spawn_monitor/1 part of the ETF boundary.
dead(Options) ->
    Parent = self(),
    {Pid, Monitor} = spawn_monitor(fun() ->
        Parent ! {encoded, self(), encode_and_release(Options)}
    end),
    Encoded = receive
        {encoded, Pid, Bytes} -> Bytes
    end,
    receive
        {'DOWN', Monitor, process, Pid, normal} -> ok
    end,
    decode_expired(Encoded).

encode_and_release(Options) ->
    Ref = counters:new(1, Options),
    ok = counters:put(Ref, 1, 73),
    term_to_binary(Ref).

decode_expired(Encoded) ->
    Ref = binary_to_term(Encoded),
    try counters:get(Ref, 1) of
        Value -> {unexpected, Value}
    catch
        error:badarg -> badarg
    end.

%% Keep explicit non-tail and tail sites for every MFA. The oracle inspects the
%% lowered production instructions rather than inferring the call shape from
%% source syntax.
encode1_call(Term) ->
    Encoded = term_to_binary(Term),
    {encoded, Encoded}.

encode1_tail(Term) ->
    term_to_binary(Term).

encode2_call(Term, Options) ->
    Encoded = term_to_binary(Term, Options),
    {encoded, Encoded}.

encode2_tail(Term, Options) ->
    term_to_binary(Term, Options).

decode1_call(Encoded) ->
    Term = binary_to_term(Encoded),
    {decoded, Term}.

decode1_tail(Encoded) ->
    binary_to_term(Encoded).

decode2_call(Encoded, Options) ->
    Term = binary_to_term(Encoded, Options),
    {decoded, Term}.

decode2_tail(Encoded, Options) ->
    binary_to_term(Encoded, Options).

call_forms() ->
    Term = {call_forms, [1, 2, 3], 3.5},
    {encoded, B1} = encode1_call(Term),
    B1Tail = encode1_tail(Term),
    {decoded, Term} = decode1_call(B1),
    Term = decode1_tail(B1Tail),
    {encoded, B2} = encode2_call(Term, [{minor_version, 2}]),
    B2Tail = encode2_tail(Term, [{minor_version, 2}]),
    {decoded, Term} = decode2_call(B2, []),
    Term = decode2_tail(B2Tail, []),
    {B1 =:= B1Tail, B2 =:= B2Tail}.

options() ->
    Term = {codec_options, #{z => 1, a => 2, 3 => three}, [1, 2, 3], 3.5},
    V0 = term_to_binary(Term, [{minor_version, 0}]),
    V1 = term_to_binary(Term, [{minor_version, 1}]),
    V2 = term_to_binary(Term, [{minor_version, 2}]),
    Deterministic = term_to_binary(Term, [deterministic]),

    Compressible = <<0:8192>>,
    Compressed = term_to_binary(Compressible, [compressed]),
    Compressed0 = term_to_binary(Compressible, [{compressed, 0}]),
    Compressed9 = term_to_binary(Compressible, [{compressed, 9}]),
    <<131, CompressedTag, _/binary>> = Compressed,
    <<131, Compressed0Tag, _/binary>> = Compressed0,
    <<131, Compressed9Tag, _/binary>> = Compressed9,

    UsedWire = term_to_binary({used_value, 42}),
    {UsedTerm, UsedBytes} =
        binary_to_term(<<UsedWire/binary, 16#AA, 16#BB>>, [used]),
    {SafeTerm, SafeBytes} = binary_to_term(UsedWire, [safe, used]),

    Local = term_to_binary(self(), [local]),
    LocalRoundTrip = binary_to_term(Local) =:= self(),

    {
        V0,
        V1,
        V2,
        Deterministic =:= V2,
        {
            CompressedTag,
            Compressed0Tag,
            Compressed9Tag,
            binary_to_term(Compressed) =:= Compressible,
            binary_to_term(Compressed0) =:= Compressible,
            binary_to_term(Compressed9) =:= Compressible
        },
        {UsedTerm, UsedBytes},
        {SafeTerm, SafeBytes},
        LocalRoundTrip
    }.

errors() ->
    NovelAtom = <<131, 119, 29, "etf_selected_novel_atom_92837">>,
    {
        capture(fun() -> term_to_binary(ok, bogus) end),
        capture(fun() -> term_to_binary(ok, [bogus]) end),
        capture(fun() -> term_to_binary(ok, [{compressed, 10}]) end),
        capture(fun() -> term_to_binary(ok, [{minor_version, 3}]) end),
        capture(fun() -> term_to_binary(ok, [deterministic, local]) end),
        capture(fun() -> binary_to_term(not_binary) end),
        capture(fun() -> binary_to_term(<<>>) end),
        capture(fun() -> binary_to_term(<<131>>) end),
        capture(fun() -> binary_to_term(<<131, 80, 0, 0, 0, 4, 1, 2>>) end),
        capture(fun corrupt_local/0),
        capture(fun() -> binary_to_term(NovelAtom, [safe]) end),
        capture(fun() -> binary_to_term(<<131, 106>>, [bogus]) end),
        capture(fun() -> binary_to_term(<<131, 106>>, [safe | bogus]) end),
        capture(fun() ->
            binary_to_term(<<131, 106>>, [{max_term_depth, 10}])
        end)
    }.

corrupt_local() ->
    Local = term_to_binary(self(), [local]),
    <<131, 121, Hash:32, _Body/binary>> = Local,
    binary_to_term(<<131, 121, Hash:32>>).

capture(Fun) ->
    try Fun() of
        Value -> {unexpected, Value}
    catch
        Class:Reason:Stack ->
            {Class, Reason, normalize_frame(Stack)}
    end.

normalize_frame([{Module, Function, Arguments, Info} | _]) ->
    {
        Module,
        Function,
        argument_count(Arguments),
        error_info(Info)
    };
normalize_frame(_) ->
    none.

argument_count([]) ->
    0;
argument_count([_]) ->
    1;
argument_count([_, _]) ->
    2;
argument_count(Arity) ->
    Arity.

error_info([{error_info, Value} | _]) ->
    Value;
error_info([_ | Rest]) ->
    error_info(Rest);
error_info(_) ->
    none.

%% The source counter stays live on one scheduler while another scheduler
%% decodes the binary and mutates through the recovered alias.
cross_encoder(Target, Backend) ->
    Ref = counters:new(1, [Backend]),
    ok = counters:put(Ref, 1, 41),
    Encoded = term_to_binary(Ref),
    Target ! {encoded, self(), Encoded},
    receive
        {mutated, Value} ->
            {Backend, counters:get(Ref, 1), Value}
    end.

cross_decoder(Observer) ->
    receive
        {encoded, Source, Encoded} ->
            Alias = binary_to_term(Encoded),
            ok = counters:put(Alias, 1, 42),
            Value = counters:get(Alias, 1),
            Source ! {mutated, Value},
            Observer ! {decoded, self()},
            decoded
    end.

%% These entry points let the selected oracle prove that a large encode and a
%% large decode install the real resident yielding holder and let a same-home
%% marker run before the codec operation completes.
large_encode(Observer, Term) ->
    Observer ! {started, self(), encode},
    Encoded = term_to_binary(Term),
    {encoded, Encoded}.

large_decode(Observer, Encoded) ->
    Observer ! {started, self(), decode},
    Term = binary_to_term(Encoded),
    {decoded, Term}.

%% Request one real major collection only after the Rust harness has observed
%% the target yield from its ETF continuation. The fixed identifier keeps the
%% request itself independent of fresh-reference construction.
gc_requester(Target) ->
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, 93106, major}
    ),
    receive
        {garbage_collect, 93106, true} -> ok
    end.

marker() ->
    marker.

wait() ->
    receive
        Message -> Message
    end.
