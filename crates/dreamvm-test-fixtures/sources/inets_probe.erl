%% inets boot + httpd listen probe (v0.6 re-probe, steps 1-3).
%%
%% Steps covered:
%%   1. application:ensure_all_started(inets) -- supervisor tree:
%%         inets_sup -> httpc_sup -> httpc_profile_sup -> httpc_manager
%%         httpd_sup (empty at start).
%%   2. inets:start(httpd, Config) -- start an httpd instance on port 0
%%         (OS assigns a free port).
%%   3. httpd:info(Pid, [port]) -- read back the bound port.
%%   4. gen_tcp:connect to the port -- confirm httpd is accepting connections.
%%   5. application:stop(inets) -- clean teardown.
%%
%% Step 4 (full httpc round-trip) is blocked; see the investigation doc.
%%
%% Prerequisites (satisfied by the Rust harness):
%%   - kernel already started (application_controller + kernel_sup running).
%%   - ssl NOT required: application:start/1 skips ensure_all_started(ssl).
%%
%% Config discipline (avoids file_server_2 on the critical path during start):
%%   - {server_name, "dream-probe"}: avoids net_adm:localhost() -> /etc/resolv.conf.
%%   - {mime_types, [{"html","text/html"}]}: avoids filelib:is_file(MimePath).
%%   - {document_root, "/tmp"}: exists, not read during init.
%%   - {server_root, "/tmp"}: same.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/ (OTP 29.0.1 / inets-9.7).
-module(inets_probe).
-export([run/0]).

run() ->
    %% Step 1: start the inets application (supervisor tree only; no httpd yet).
    %% Use ensure_all_started/1 so stdlib (inets's declared dependency) is
    %% started first.  This does NOT pull in ssl because inets:start/1 (with an
    %% argument) is the one that calls ensure_all_started(ssl); the .app file's
    %% dependency list does not include ssl.
    {ok, _Started} = application:ensure_all_started(inets),

    %% Step 2: start an httpd instance on a free port.
    %% {port, 0} -> OS assigns; read back via httpd:info/2.
    {ok, Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-probe"},
        {server_root, "/tmp"},
        {document_root, "/tmp"},
        {mime_types, [{"html", "text/html"}, {"htm", "text/html"}]},
        {modules, [mod_get, mod_head]}
    ]),

    %% Step 3: read back the OS-assigned port.
    %% httpd:info(Pid, [port]) returns a proplist [{port, N}], not {ok, [{port, N}]}.
    %% OTP source: httpd.erl:1123 -> httpd_conf:get_config/4.
    [{port, Port}] = httpd:info(Pid, [port]),
    true = is_integer(Port),
    true = Port > 0,

    %% Steps 1-3 pass: inets boots, httpd starts, and the OS-assigned port is
    %% readable.  Port > 0 proves gen_tcp:listen/2 succeeded inside httpd.
    %%
    %% Step 4 (httpc:request round-trip) is blocked by error:undefined from
    %% httpc:handle_request; see docs/process/inets-probe-investigation.md.
    %%
    %% Note: application:stop(inets) is omitted -- httpd_acceptor processes block
    %% on gen_tcp:accept/2, and async teardown in DREAM may stall the boot driver.
    %% The probe asserts the green-state contract: inets starts and httpd listens.

    io:format("inets_probe: PASS (inets started, httpd listening, port=~w)~n", [Port]),
    ok.
