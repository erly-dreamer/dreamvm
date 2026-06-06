%% dets readiness probe.
%%
%% Exercises the minimal dets path:
%%   open_file -> insert -> lookup -> close
%%
%% This is the smallest possible probe that touches every layer of the
%% dets call chain on DREAM. Success on C BEAM; first failure on DREAM
%% names the concrete blocker.
%%
%% OTP call chain under investigation:
%%   dets:open_file/2
%%     -> dets_server:open_file/2      (gen_server call to 'dets' process)
%%     -> dets_server:ensure_started/0 (starts dets_sup + dets_server under kernel_safe_sup)
%%     -> supervisor:start_child(kernel_safe_sup, DetsSupSpec)
%%     -> dets_sup:start_link/0        (simple_one_for_one supervisor)
%%     -> dets:istart_link/1           (table-per-process gen_server)
%%     -> dets:internal_open/3         (opens the file via dets_utils:open/2)
%%     -> file:open(FileName, [raw, binary, read, write])
%%        NOTE: raw mode -> prim_file:open directly, NOT file_server_2
%%   dets:insert/2
%%     -> gen_server call to the table pid
%%   dets:lookup/2
%%     -> gen_server call to the table pid
%%   dets:close/1
%%     -> dets_server:close/1
%%
%% Expected on C BEAM: ok
%% Expected first failure on DREAM: dets_server not started because
%%   kernel_safe_sup does not exist (gated on file_server_2 B2).
-module(dets_probe).

-export([run/0]).

run() ->
    File = "/tmp/dream_dets_probe.dets",
    %% Clean up any leftover file from a previous run.
    _ = file:delete(File),

    %% Step 1: open_file
    {ok, my_dets} = dets:open_file(my_dets, [{file, File}]),

    %% Step 2: insert
    ok = dets:insert(my_dets, {k, v}),

    %% Step 3: lookup
    [{k, v}] = dets:lookup(my_dets, k),

    %% Step 4: close
    ok = dets:close(my_dets),

    ok.
