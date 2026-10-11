%% Validate the append result before the effect, so the caller's target
%% CallExt can hand off before compound equality is checked.
-module(term_call_ext_effect_target).
-export([once/1]).

once(Appended) ->
    case Appended of
        [0] -> erlang:put(term_call_ext_effect_target, stored);
        _ -> unexpected_append
    end.
