%% Real local-call NIF-stub fixture for the Env/process-pole dispatch path.
%%
%% `local_consume/1` compiles to a local `call` into the function whose entry
%% begins with `nif_start`. DREAM's lowering pass replaces that marker with a
%% `NifStartBifIntercept` carrying the resolver's process-BIF sentinel. The
%% interpreter must decode the sentinel back to the Env slot instead of passing
%% it to the stateless BIF table.
%%
%% Regenerate from the repository root with the mise.toml-pinned OTP 29.0.5:
%%
%%   mise exec -- erlc +deterministic \
%%     -o crates/dreamvm-interp/tests/fixtures \
%%     crates/dreamvm-interp/tests/fixtures/dreamvm_rustler_timeslice_test.erl
-module(dreamvm_rustler_timeslice_test).

-export([
    runtime_load/0,
    runtime_admission/0,
    runtime_outcomes/0,
    runtime_codec/0,
    runtime_sends/0,
    runtime_resource/0,
    runtime_cross_home/1,
    runtime_cross_home_receiver/0,
    runtime_cancel/0,
    runtime_set_dirty_online/1,
    local_consume/1,
    local_fallible_consume/1,
    rustler_consume_timeslice/1,
    rustler_fallible_consume_timeslice/1
]).
-nifs([
    {rustler_consume_timeslice, 1},
    {rustler_fallible_consume_timeslice, 1}
]).

local_consume(Percent) ->
    {ok, rustler_consume_timeslice(Percent)}.

local_fallible_consume(Percent) ->
    rustler_fallible_consume_timeslice(Percent).

rustler_consume_timeslice(_Percent) ->
    erlang:nif_error(nif_not_loaded).

rustler_fallible_consume_timeslice(_Percent) ->
    erlang:nif_error(nif_not_loaded).

%% Ordinary generated callbacks are entered through the same real local stubs.
%% The stock ported-NIF corpus supplies the return and exception precedents.
runtime_load() -> erlang:load_nif("rustler-smoke", ok).

%% Compare actual generated callbacks with the executing BEAM primitives.
%% The stock Rustler oracle also checks the same 64-byte retention threshold.
runtime_codec() ->
    %% Hash words and the tuple ETF below come from pinned OTP 29.0.5.
    codec_terms([{42, 30328728}, {1 bsl 80, 82350342}, {1.5, 10380315},
                 {ready, 7911353}, {[], 113427502}, {[1, 2], 13006701},
                 {[1 | tail], 94562418}, {{ready, <<1, 2, 3>>}, 22987757},
                 {#{z => 1, a => 2}, 104667715}, {<<5:3>>, 133543196},
                 {fun erlang:length/1, 123604480}]),
    {<<131,104,2,119,5,114,101,97,100,121,109,0,0,0,3,1,2,3>>, _} =
        rustler_consume_timeslice({codec, {ready, <<1, 2, 3>>}}),
    codec_result(self(), rustler_consume_timeslice({codec, self()})),
    Ref = make_ref(),
    codec_result(Ref, rustler_fallible_consume_timeslice({codec, Ref})),
    Fun = fun(X) -> {X, 42} end,
    codec_result(Fun, rustler_fallible_consume_timeslice({codec, Fun})),
    {true, true, 77} = rustler_consume_timeslice({resource_roundtrip, 77}),
    {true, true, 78} = rustler_fallible_consume_timeslice({resource_roundtrip, 78}),
    Parent = binary:copy(<<7>>, 1024),
    subbinary_lengths(Parent, [0, 1, 64, 65, 128]),
    Outer = rustler_consume_timeslice({subbinary, Parent, 123, 128}),
    Nested = rustler_fallible_consume_timeslice({subbinary, Outer, 10, 65}),
    65 = byte_size(Nested),
    1024 = binary:referenced_byte_size(Nested),
    true = Nested =:= binary:copy(<<7>>, 65),
    ok.

codec_terms([]) -> ok;
codec_terms([{Term, ExpectedHash} | Rest]) ->
    {_, ExpectedHash} = Normal = rustler_consume_timeslice({codec, Term}),
    {_, ExpectedHash} = Dirty = rustler_fallible_consume_timeslice({codec, Term}),
    codec_result(Term, Normal),
    codec_result(Term, Dirty),
    codec_terms(Rest).

codec_result(Term, {External, Hash}) ->
    true = Hash =:= erlang:phash2(Term),
    true = binary_to_term(External) =:= Term,
    case is_map(Term) of
        true -> ok;
        false ->
            Expected = term_to_binary(Term),
            case External =:= Expected of
                true -> ok;
                false -> error({codec_external_mismatch, Term, External, Expected})
            end
    end.

subbinary_lengths(_, []) -> ok;
subbinary_lengths(Parent, [Length | Rest]) ->
    Normal = rustler_consume_timeslice({subbinary, Parent, 123, Length}),
    Dirty = rustler_fallible_consume_timeslice({subbinary, Parent, 123, Length}),
    true = Normal =:= binary:part(Parent, 123, Length),
    true = Dirty =:= Normal,
    Referenced = case Length =< 64 of true -> Length; false -> 1024 end,
    Referenced = binary:referenced_byte_size(Normal),
    Referenced = binary:referenced_byte_size(Dirty),
    subbinary_lengths(Parent, Rest).

runtime_outcomes() ->
    {ok, {kept, [1, 2], 41}} = normal_case(0),
    {error, {raised, 77}, rustler_consume_timeslice, [1], 1} = normal_case(1),
    {error, badarg, rustler_consume_timeslice, [2], 1} = normal_case(2),
    {error, nif_panicked, rustler_consume_timeslice, [3], 1} = normal_case(3),
    {ok, true} = normal_case(4),
    {ok, {kept, [1, 2], 41}} = dirty_case(0),
    {error, {raised, 77}, rustler_fallible_consume_timeslice, [1], 1} = dirty_case(1),
    {error, badarg, rustler_fallible_consume_timeslice, [2], 1} = dirty_case(2),
    {error, nif_panicked, rustler_fallible_consume_timeslice, [3], 1} = dirty_case(3),
    {ok, false} = dirty_case(4),
    ok.

normal_case(Input) ->
    try rustler_consume_timeslice(Input) of Result -> {ok, Result}
    catch error:Reason:Stack -> native_error(Reason, Stack) end.

dirty_case(Input) ->
    try rustler_fallible_consume_timeslice(Input) of Result -> {ok, Result}
    catch error:Reason:Stack -> native_error(Reason, Stack) end.

native_error(Reason, [{?MODULE, Function, Args, _} | _] = Stack) ->
    {error, Reason, Function, Args, count_frame(Function, Stack)}.

count_frame(_, []) -> 0;
count_frame(Function, [{?MODULE, Function, _, _} | Rest]) -> 1 + count_frame(Function, Rest);
count_frame(Function, [_ | Rest]) -> count_frame(Function, Rest).

runtime_sends() ->
    true = rustler_consume_timeslice(5),
    receive 73 -> ok after 1000 -> error(normal_send_missing) end,
    true = rustler_fallible_consume_timeslice(5),
    receive 73 -> ok after 1000 -> error(dirty_send_missing) end.

runtime_resource() ->
    Ref = rustler_consume_timeslice({new, 41}),
    {rustler_consume_timeslice({read, Ref}),
     rustler_fallible_consume_timeslice({read, Ref}),
     Ref =:= rustler_fallible_consume_timeslice({echo, Ref}),
     byte_size(rustler_fallible_consume_timeslice({binary, Ref}))}.

runtime_cross_home_receiver() -> receive 73 -> ok end.

runtime_cross_home(Target) ->
    true = register(rustler_dirty_cross_home, Target),
    rustler_fallible_consume_timeslice({Target, 73}).

runtime_cancel() ->
    Ref = rustler_consume_timeslice({new, 99}),
    rustler_fallible_consume_timeslice({hold, Ref}).

runtime_admission() -> dirty_case(0).

runtime_set_dirty_online(Count) ->
    erlang:system_flag(dirty_cpu_schedulers_online, Count).
