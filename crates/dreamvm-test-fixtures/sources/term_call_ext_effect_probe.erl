%% A synchronous append CallExt plus effectful cross-module CallExt for the
%% scoped term-control scheduler path. Old values expose target or suffix replay.
-module(term_call_ext_effect_probe).
-export([start/0, run/2, start_self/0, run_self/2, once/1]).

%% Enter through bytecode so the scheduler's ordinary local-call nomination
%% path can select run/2 after its exact artifact has been prepared.
start() ->
    run([0], []).

run(Left, Right) ->
    case term_call_ext_effect_target:once(Left ++ Right) of
        undefined ->
            case erlang:put(term_call_ext_effect_after, stored) of
                undefined -> complete;
                _ -> caller_suffix_replayed
            end;
        _ -> target_replayed
    end.

%% An exported self-call uses current-code admission but inherits the exact
%% active module owner. Keep both effect receipts identical to the peer case.
start_self() ->
    run_self([0], []).

run_self(Left, Right) ->
    case ?MODULE:once(Left ++ Right) of
        undefined ->
            case erlang:put(term_call_ext_effect_after, stored) of
                undefined -> complete;
                _ -> caller_suffix_replayed
            end;
        _ -> target_replayed
    end.

once(Appended) ->
    case Appended of
        [0] -> erlang:put(term_call_ext_effect_target, stored);
        _ -> unexpected_append
    end.
