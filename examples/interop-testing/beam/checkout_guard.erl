-module(checkout_guard).
-export([decision/2]).

decision(Amount, FailedAttempts) ->
    %% RiskCall::Score encodes as this ordinary Erlang tuple. There is no
    %% bridge object or generated BEAM client between this module and Rust.
    case gen_server:call(risk_engine, {score, Amount, FailedAttempts}) of
        {risk, Score} when Score >= 80 -> review;
        {risk, _Score} -> approve
    end.
