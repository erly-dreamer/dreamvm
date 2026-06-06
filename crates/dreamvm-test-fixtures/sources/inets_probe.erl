%% inets boot + httpd listen + httpc round-trip probe (v0.6 re-probe, steps 1-4).
%%
%% Steps covered:
%%   1. application:ensure_all_started(inets) -- supervisor tree.
%%   2. inets:start(httpd, Config) -- httpd instance on port 0.
%%   3. httpd:info(Pid, [port]) -- read back the bound port.
%%   4. httpc:request/4 -- full HTTP client round-trip to the local httpd.
%%
%% Step 4 uses an explicit ssl option to bypass public_key:cacerts_get().
%% The probe target is http:// (not https://), so ssl options are ignored by
%% httpc_handler when connecting -- this is correct BEAM semantics.
%%
%% Root blockers resolved by this commit:
%%   - erlang:alias/0,1 dispatch (intercepted in dispatch_runtime_bif)
%%   - gen_tcp:connect/4 missing native BIF (added; httpc_handler uses the 4-arg form)
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/ (OTP 29.0.1 / inets-9.7).
-module(inets_probe).
-export([run/0]).

run() ->
    %% Step 1: start inets supervisor tree.
    {ok, _Started} = application:ensure_all_started(inets),

    %% Step 2: start httpd on a free port.
    {ok, Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-probe"},
        {server_root, "/tmp"},
        {document_root, "/tmp"},
        {mime_types, [{"html", "text/html"}, {"htm", "text/html"}]},
        {modules, [mod_get, mod_head]}
    ]),

    %% Step 3: read back the OS-assigned port.
    [{port, Port}] = httpd:info(Pid, [port]),
    true = is_integer(Port),
    true = Port > 0,

    %% Step 4: httpc:request/4 with explicit ssl option to skip cacerts loading.
    %% httpc:request/1 triggers public_key:cacerts_get() via the lazy ssl default.
    %% For an http:// URL, ssl options are ignored during the actual TCP connection;
    %% providing {ssl, [{verify, verify_none}]} avoids the cacerts codepath while
    %% preserving correct BEAM semantics for the probe target (plain HTTP).
    %%
    %% OTP: httpc:http_options_default/0 uses {value_lazy, SslOptsLazyFn} for the
    %% ssl option; when the user provides {ssl, Opts} in HttpOptions, the lazy
    %% evaluator is NOT called (httpc.erl:1393-1420, httpc.erl:1487).
    Url = lists:flatten(io_lib:format("http://127.0.0.1:~w/", [Port])),
    io:format("inets_probe: step 4 httpc:request ~p~n", [Url]),
    HttpOptions = [{ssl, [{verify, verify_none}]}],
    Result = httpc:request(get, {Url, []}, HttpOptions, []),
    io:format("inets_probe: httpc result: ~p~n", [Result]),
    case Result of
        {ok, {{_Version, Code, _Reason}, _Headers, _Body}} when Code >= 200, Code < 500 ->
            io:format("inets_probe: PASS (inets started, httpd listening, port=~w, HTTP ~w)~n",
                      [Port, Code]),
            ok;
        {ok, Other} ->
            error({httpc_unexpected_ok, Other});
        {error, Reason} ->
            error({httpc_error, Reason})
    end.
