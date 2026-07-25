%% C-BEAM side of the higher-order native external-fun differential shape.
%% DREAM overlays matching native registrations in the scheduler test.
-module(native_ho_native_target).

-export([dirty/1, normal/1]).

dirty(Value) ->
    Value + 1.

normal(Value) ->
    Value + 1.
