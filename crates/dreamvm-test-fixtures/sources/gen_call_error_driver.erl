%% gen:call/4 error-shape differential driver (vs OTP 29.0.1).
%%
%% Proves that DREAM raises the exact exit reasons OTP does:
%%   7. gen:call/4 noproc  -> exit(noproc)
%%   8. gen:call/4 timeout -> exit(timeout)  (process alive but never replies)
%%
%% run/0 returns `ok` on full success; any divergence is a badmatch crash.
-module(gen_call_error_driver).
-export([run/0, stay_alive/0]).

run() ->
    %% (7) noproc: call a dead pid -- monitor fires with noproc before message.
    DeadPid = list_to_pid("<0.99999.0>"),
    noproc = try gen:call(DeadPid, '$gen_call', req, 5000)
             catch exit:Reason7 -> Reason7
             end,

    %% (8) timeout: call a live process that receives but never replies.
    %% spawn/1 gives a plain process; it stays alive (loops on receive) so
    %% the monitor never fires and the after-clause triggers exit(timeout).
    P = spawn(?MODULE, stay_alive, []),
    timeout = try gen:call(P, '$gen_call', req, 50)
              catch exit:Reason8 -> Reason8
              end,
    exit(P, kill),

    ok.

stay_alive() ->
    receive _Any -> stay_alive() end.
