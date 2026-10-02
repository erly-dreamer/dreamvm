%% C-BEAM side of the higher-order native external-fun differential shape.
%% DREAM overlays matching native registrations in the scheduler test.
-module(native_ho_native_target).

-export([load/0, dirty/1, normal/1]).

%% DREAM activates the generated Rustler callback through this real call.
%% Stock OTP probes continue to execute the Erlang callback bodies.
load() -> erlang:load_nif("native_ho_native_target", 0).

dirty(Value) ->
    Value + 1.

normal(Value) ->
    Value + 1.
