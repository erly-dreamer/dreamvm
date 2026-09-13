%% Default-profile counters MagicRef ETF identity differential.
-module(counters_magic_ref_etf).
-export([run/0]).

run() ->
    {
        live([atomics]),
        live([write_concurrency]),
        dead([atomics]),
        dead([write_concurrency])
    }.

live(Options) ->
    Ref = counters:new(1, Options),
    ok = counters:put(Ref, 1, 41),
    Encoded = term_to_binary(Ref),
    Alias = binary_to_term(Encoded),
    ok = counters:put(Alias, 1, 42),
    {
        is_reference(element(2, Alias)),
        Ref =:= Alias,
        counters:get(Ref, 1)
    }.

dead(Options) ->
    Encoded = encode_and_release(Options),
    true = garbage_collect(),
    Ref = binary_to_term(Encoded),
    {
        is_reference(element(2, Ref)),
        try counters:get(Ref, 1) of
            Value -> {unexpected, Value}
        catch
            error:badarg -> badarg
        end
    }.

encode_and_release(Options) ->
    Ref = counters:new(1, Options),
    ok = counters:put(Ref, 1, 73),
    term_to_binary(Ref).
