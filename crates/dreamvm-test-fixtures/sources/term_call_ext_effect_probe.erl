%% Real CallExt effects for the scoped term-control scheduler path.
%% The returned old values make an accidental callback or suffix replay visible.
-module(term_call_ext_effect_probe).
-export([run/0]).

run() ->
    case erlang:put(term_call_ext_effect_before, stored) of
        undefined ->
            case term_call_ext_effect_target:once() of
                undefined ->
                    case erlang:put(term_call_ext_effect_after, stored) of
                        undefined -> complete;
                        _ -> caller_suffix_replayed
                    end;
                _ -> target_replayed
            end;
        _ -> first_effect_replayed
    end.
