%% gss_worker_named: the supervised, registered variant of gss_worker. It
%% registers itself under the local name `gss_w` at start (so the driver can
%% re-resolve the restarted pid via whereis/1) and delegates every gen_server
%% callback to gss_worker so the rich behaviour is shared, not duplicated.
%%
%% Registering via gen_server:start_link({local, Name}, ...) means the
%% supervisor's restart re-registers the new child under the same name, which is
%% exactly the OTP pattern for "find the worker after a restart".
-module(gss_worker_named).
-behaviour(gen_server).

-export([start_link/0]).
-export([init/1, handle_call/3, handle_cast/2, handle_info/2,
         handle_continue/2, terminate/2, code_change/3, format_status/1]).

start_link() ->
    gen_server:start_link({local, gss_w}, ?MODULE, [], []).

init(Opts)               -> gss_worker:init(Opts).
handle_call(M, F, S)     -> gss_worker:handle_call(M, F, S).
handle_cast(M, S)        -> gss_worker:handle_cast(M, S).
handle_info(M, S)        -> gss_worker:handle_info(M, S).
handle_continue(C, S)    -> gss_worker:handle_continue(C, S).
terminate(R, S)          -> gss_worker:terminate(R, S).
code_change(O, S, E)     -> gss_worker:code_change(O, S, E).
format_status(St)        -> gss_worker:format_status(St).
