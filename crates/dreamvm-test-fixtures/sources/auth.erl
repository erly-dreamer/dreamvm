%% Cookie-sync stand-in for a bare test VM that has no running auth server.
%% The native net_kernel child runs auth:sync_cookie/0 before it reports
%% readiness (OTP start_protos synchronizes the cookie after set_node). Tests
%% that exercise only the start-queue custody around that step load this module
%% in place of the real kernel `auth` server, which needs a booted kernel.
-module(auth).
-export([sync_cookie/0]).
sync_cookie() -> true.
