%% A module an application bundle carries, for the embedded application-boot
%% tests in dreamvm-host-runtime.
-module(bundle_calc).
-export([triple/1]).

triple(X) -> X * 3.
