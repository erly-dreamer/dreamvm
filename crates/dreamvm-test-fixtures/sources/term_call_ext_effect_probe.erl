%% A synchronous append CallExt plus effectful cross-module CallExt for the
%% scoped term-control scheduler path. Old values expose target or suffix replay.
-module(term_call_ext_effect_probe).
-export([start/0, run/2]).

%% Enter through bytecode so the scheduler's ordinary local-call nomination
%% path can select run/2 after its exact artifact has been prepared.
start() ->
    run([0], []).

run(Left, Right) ->
    case Left ++ Right of
        [0] ->
            case term_call_ext_effect_target:once() of
                undefined ->
                    case erlang:put(term_call_ext_effect_after, stored) of
                        undefined -> complete;
                        _ -> caller_suffix_replayed
                    end;
                _ -> target_replayed
            end;
        _ -> unexpected_append
    end.
