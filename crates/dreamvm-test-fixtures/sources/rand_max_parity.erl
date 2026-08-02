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
%% OTP 29.0.1 source:
%%   lib/stdlib/src/rand.erl (uniform_real_s/1, ?BC, normal_s/1,3, get_52/1)
-module(rand_max_parity).
-export([run/0]).

run() ->
    [run_algorithm(exsplus, 15),
     run_algorithm(exs64, 92),
     run_algorithm(exs1024, 169)].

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
