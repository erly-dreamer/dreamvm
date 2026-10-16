%% Public-MFA differential oracle for the legacy max-based rand handlers.
%%
%% Each fixed seed makes the first low-56-bit word fall in 1..(2^49-1),
%% forcing uniform_real_s/1 through the rare refill arm and its ?BC bit-length
%% calculation:
%%
%%   exsplus seed 15  -> 148041538563396 (48 bits)
%%   exs64 seed 92    -> 314615420918711 (49 bits)
%%   exs1024 seed 169 -> 175518891853284 (48 bits)
%%
%% Exact IEEE-754 bits make float differences unambiguous.  Projecting the
%% public state tuple to {type, raw_state} also checks every call's state
%% advancement without comparing OTP's implementation funs in the handler.
%%
%% OTP 29.0.5 source:
%%   lib/stdlib/src/rand.erl (uniform_real_s/1, ?BC, normal_s/1,3, get_52/1)
-module(rand_max_parity).
-export([run/0]).

run() ->
    [run_algorithm(exsplus, 15),
     run_algorithm(exs64, 92),
     run_algorithm(exs1024, 169),
     run_plugin(),
     run_seed_state()].

run_algorithm(Algorithm, RefillSeed) ->
    State0 = rand:seed_s(Algorithm, RefillSeed),
    {UniformReal, State1} = rand:uniform_real_s(State0),
    {Normal, State2} = rand:normal_s(State1),
    {ScaledNormal, State3} = rand:normal_s(5.0, 2.0, State2),
    UniformState0 = rand:seed_s(Algorithm, {1, 2, 3}),
    {UniformBits, UniformState1} = take_uniform_bits(6, UniformState0, []),
    {Algorithm,
     float_bits(UniformReal), project_state(State1),
     float_bits(Normal), project_state(State2),
     float_bits(ScaledNormal), project_state(State3),
     UniformBits, project_state(UniformState1)}.

take_uniform_bits(0, State, Acc) ->
    {lists:reverse(Acc), State};
take_uniform_bits(Count, State0, Acc) ->
    {Value, State1} = rand:uniform_s(State0),
    take_uniform_bits(Count - 1, State1, [float_bits(Value) | Acc]).

float_bits(Float) ->
    <<Bits:64/unsigned-integer>> = <<Float:64/float>>,
    Bits.

project_state({#{type := exs1024}, {Forward, Reverse}}) ->
    {exs1024, Forward ++ lists:reverse(Reverse)};
project_state({#{type := Type}, RawState}) ->
    {Type, RawState}.

%% rand owns the protocol and dictionary, not the generator implementation.
%% Captured binary and caller identity must survive GC inside a handler fun.
run_plugin() ->
    Owner = self(),
    Payload = binary:copy(<<"plugin-root">>, 256),
    put(plugin_owner, Owner),
    put(plugin_calls, []),
    self() ! {plugin_unread, Payload},
    Hook = fun(Name) ->
        Owner = self(),
        Owner = get(plugin_owner),
        true = erts_internal:garbage_collect(major),
        2816 = byte_size(Payload),
        put(plugin_calls, [Name | get(plugin_calls)])
    end,
    Next = fun(Raw) ->
        Hook(next),
        {(1 bsl 55) + Raw, Raw + 1}
    end,
    Handler = #{type => plugin,
                bits => 56,
                next => Next,
                uniform => fun({Api, Raw}) ->
                    Hook(uniform),
                    {0.25, {Api, Raw + 1}}
                end,
                uniform_n => fun(N, {Api, Raw}) ->
                    Hook(uniform_n),
                    {N, {Api, Raw + 1}}
                end,
                jump => fun({Api, Raw}) ->
                    Hook(jump),
                    {Api, Raw + 10}
                end,
                bytes => fun(N, {Api, Raw}) ->
                    Hook(bytes),
                    {binary:part(Payload, 0, N), {Api, Raw + 1}}
                end},
    Initial = {Handler, 0},
    Initial = rand:seed_s(Initial),
    Initial = rand:seed(Initial),
    0.25 = rand:uniform(),
    17 = rand:uniform(17),
    {Handler, 12} = rand:jump(),
    <<"plu">> = rand:bytes(3),
    {plugin, 13} = rand:export_seed(),
    [uniform, uniform_n, jump, bytes] =
        lists:reverse(erase(plugin_calls)),

    %% Removing overrides exercises OTP's next-based float/integer/byte paths.
    put(plugin_calls, []),
    Fallback = {#{type => plugin, bits => 56, next => Next}, 0},
    {Float, F1} = rand:uniform_s(Fallback),
    {Integer, F2} = rand:uniform_s(8, F1),
    {Bytes, F3} = rand:bytes_s(3, F2),
    [next, next, next] = lists:reverse(erase(plugin_calls)),
    #{next := PublishedNext} = element(1, rand:seed_s(exsss, {1, 2, 3})),
    true = is_function(PublishedNext, 1),

    %% A failed implicit draw must not publish a replacement dictionary seed.
    Fault = {Handler#{uniform => fun(_) -> error(plugin_fault) end}, 41},
    Fault = rand:seed(Fault),
    try rand:uniform() of
        _ -> error(missing_plugin_error)
    catch
        error:plugin_fault -> ok
    end,
    Fault = get(rand_seed),
    put(plugin_calls, []),
    Initial = rand:seed(Initial),
    0.25 = rand:uniform(),
    [uniform] = erase(plugin_calls),
    receive {plugin_unread, Payload} -> ok
    after 0 -> error(missing_original_mail)
    end,
    Owner = erase(plugin_owner),
    {plugin, float_bits(Float), Integer, Bytes, project_state(F3),
     rand:export_seed()}.

%% OTP rand.erl owns list seeds, wide rejection sampling, dictionary state,
%% and the ring algorithms' jump callbacks. Compare values and exported states
%% directly, without handler fun identities or statistical tolerances.
run_seed_state() ->
    Seed = rand:seed_s(exsss, [12345678, 12345678]),
    {exsss, [12345678 | 12345678]} = rand:export_seed_s(Seed),
    Wide = lists:map(fun wide/1,
                     [exsss, exsp, exrop, exs1024s, exs1024, exro928ss,
                      exs64, exsplus]),
    rand:seed(exsss, {1, 2, 3}),
    BeforeErase = rand:export_seed(),
    erase(rand_seed),
    undefined = AfterErase = rand:export_seed(),
    Jumps = lists:map(fun jump/1, [exs1024s, exs1024, exro928ss]),
    {rand:export_seed_s(Seed), Wide, BeforeErase, AfterErase, Jumps}.

wide(Algorithm) ->
    {Values, State} = draw_wide(32, rand:seed_s(Algorithm, {1, 2, 3}), []),
    %% The former truncated stream never reaches the upper half of this range.
    true = lists:max(Values) > (1 bsl 127),
    {Algorithm, Values, State}.

draw_wide(0, State, Acc) ->
    {lists:reverse(Acc), rand:export_seed_s(State)};
draw_wide(Count, State, Acc) ->
    {Value, Next} = rand:uniform_s(1 bsl 128, State),
    draw_wide(Count - 1, Next, [Value | Acc]).

jump(Algorithm) ->
    Initial = rand:seed_s(Algorithm, {1, 2, 3}),
    Explicit = rand:export_seed_s(rand:jump(Initial)),
    false = Explicit =:= rand:export_seed_s(Initial),
    rand:seed(Algorithm, {1, 2, 3}),
    rand:jump(),
    Explicit = rand:export_seed(),
    {Algorithm, Explicit}.
