%% httpd mod_cgi differential probe (DREAM vs C BEAM).
%%
%% Sibling to `httpd_modchain_probe` (mod_esi + the deep mod chain). Where that
%% probe exercises the in-VM Erlang-handler path (mod_esi), this one exercises
%% mod_cgi: a `{script_alias, {"/cgi-bin/", Dir}}` maps a URL onto an EXTERNAL
%% EXECUTABLE the httpd runs via `open_port({spawn, Script}, [binary, stream,
%% {cd, Dir}, {env, Env}])`. The CGI environment variables (REQUEST_METHOD,
%% QUERY_STRING, SCRIPT_NAME, CONTENT_LENGTH, the HTTP_* request headers) are
%% passed on the child's environment; the request entity body is fed on the
%% child's stdin; the script's stdout (a CGI response: a `Content-Type:` /
%% `Status:` / `Location:` header block, a blank line, then the body) is parsed
%% by httpd_cgi and turned into the HTTP response.
%%
%% mod_cgi is deprecated upstream (in favour of mod_esi) and is NOT in the
%% default module chain, so it is wired in explicitly via `{modules, [...]}`.
%%
%% The probe seeds a small POSIX `/bin/sh` CGI script on disk (chmod +x), boots
%% inets httpd with the script alias + mod_cgi in the chain, and fires raw
%% gen_tcp HTTP requests:
%%
%%   CGI_GET     -- GET with a query string + a custom request header; the script
%%                  echoes its CGI env (the env-var passing contract).
%%   CGI_POST    -- POST with an entity body; the script echoes CONTENT_LENGTH +
%%                  the body it read from stdin (the stdin request-body contract).
%%   CGI_STATUS  -- the script emits a `Status: 201 Created` CGI header -> 201
%%                  (the CGI Status-header -> HTTP status contract).
%%   CGI_HEAD    -- a HEAD request: headers only, no body (mod_cgi HEAD path).
%%
%% The SAME .beam runs on DREAM (BootExecutor) and C BEAM (erl); the two
%% normalized byte-streams are diffed. Volatile headers (Date/Server) are folded
%% to a token; status lines, Content-Type, the echoed CGI env, the stdin body,
%% and the chunk framing are the contract under test.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/src/http_server/
%% (OTP 29.0.1 / inets-9.7): mod_cgi.erl, httpd_cgi.erl, httpd_script_env.erl.
-module(httpd_cgi_probe).
-export([run/1]).

%% Args: [Root, OutFile]. Root is a hermetic document root created by the caller;
%% OutFile is where the normalized response bytes are written.
run([Root, OutFile]) when is_list(Root), is_list(OutFile) ->
    CgiBin = filename:join(Root, "cgi-bin"),
    ok = file:make_dir(CgiBin),
    seed_scripts(CgiBin),

    {ok, _Started} = application:ensure_all_started(inets),
    {ok, Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-httpd-cgi"},
        {server_root, Root},
        {document_root, Root},
        {mime_types, [
            {"html", "text/html"},
            {"txt", "text/plain"}
        ]},
        %% Map /cgi-bin/* onto the on-disk executable directory. The trailing
        %% slash on both the URL prefix and the target is the OTP convention
        %% (mod_alias:real_script_name).
        {script_alias, {"/cgi-bin/", CgiBin ++ "/"}},
        %% mod_cgi is deprecated and NOT in ?DEFAULT_MODS, so it must be named
        %% explicitly. mod_alias resolves the script path, mod_cgi execs it.
        {modules, [mod_alias, mod_cgi, mod_get, mod_head]}
    ]),
    [{port, Port}] = httpd:info(Pid, [port]),
    true = is_integer(Port) andalso Port > 0,

    Blocks = [
        %% GET: the script echoes its CGI environment. The env-var passing
        %% contract: REQUEST_METHOD, QUERY_STRING, SCRIPT_NAME, the HTTP_*
        %% request headers, GATEWAY_INTERFACE, SERVER_PROTOCOL.
        scenario("CGI_GET", Port,
            "GET /cgi-bin/echoenv.sh?a=1&b=2 HTTP/1.0\r\n"
            "Host: localhost\r\nX-Dream: hello\r\n\r\n"),
        %% POST: the script echoes CONTENT_LENGTH + the entity body it read
        %% from stdin. The stdin request-body contract.
        scenario("CGI_POST", Port,
            "POST /cgi-bin/echoenv.sh HTTP/1.0\r\n"
            "Host: localhost\r\nContent-Length: 9\r\n\r\nkey=value"),
        %% The script emits a `Status: 201 Created` CGI header -> HTTP 201.
        scenario("CGI_STATUS_201", Port,
            "GET /cgi-bin/status.sh HTTP/1.0\r\nHost: localhost\r\n\r\n"),
        %% HEAD: headers only, no body bytes.
        scenario("CGI_HEAD", Port,
            "HEAD /cgi-bin/echoenv.sh HTTP/1.0\r\nHost: localhost\r\n\r\n")
    ],

    ok = file:write_file(OutFile, iolist_to_binary(Blocks)),
    _ = Pid,
    io:format("HTTPD_CGI_DONE~n", []),
    ok.

%% Seed the on-disk CGI scripts. Each is a POSIX `/bin/sh` script made
%% executable (mod_cgi's is_executable/1 -> os:find_executable/2 gate).
seed_scripts(CgiBin) ->
    %% echoenv.sh: emit a CGI response that echoes the stable CGI env vars. It
    %% reads stdin ONLY when CONTENT_LENGTH is a positive integer -- a GET never
    %% has its stdin write-side closed by httpd, so an unconditional `cat` would
    %% block until the script timeout. `dd` bounded by CONTENT_LENGTH reads
    %% exactly the entity body and no more.
    EchoEnv =
        <<"#!/bin/sh\n"
          "printf 'Content-Type: text/plain\\r\\n\\r\\n'\n"
          "printf 'REQUEST_METHOD=%s\\n' \"${REQUEST_METHOD}\"\n"
          "printf 'QUERY_STRING=%s\\n' \"${QUERY_STRING}\"\n"
          "printf 'SCRIPT_NAME=%s\\n' \"${SCRIPT_NAME}\"\n"
          "printf 'SERVER_PROTOCOL=%s\\n' \"${SERVER_PROTOCOL}\"\n"
          "printf 'GATEWAY_INTERFACE=%s\\n' \"${GATEWAY_INTERFACE}\"\n"
          "printf 'SERVER_SOFTWARE=%s\\n' \"${SERVER_SOFTWARE}\"\n"
          "printf 'HTTP_HOST=%s\\n' \"${HTTP_HOST}\"\n"
          "printf 'HTTP_X_DREAM=%s\\n' \"${HTTP_X_DREAM}\"\n"
          "printf 'CONTENT_LENGTH=%s\\n' \"${CONTENT_LENGTH}\"\n"
          "if [ -n \"${CONTENT_LENGTH}\" ] && [ \"${CONTENT_LENGTH}\" -gt 0 ] 2>/dev/null; then\n"
          "  BODY=$(dd bs=1 count=\"${CONTENT_LENGTH}\" 2>/dev/null)\n"
          "  printf 'STDIN=%s\\n' \"${BODY}\"\n"
          "fi\n">>,
    EchoPath = filename:join(CgiBin, "echoenv.sh"),
    ok = file:write_file(EchoPath, EchoEnv),
    ok = make_executable(EchoPath),

    %% status.sh: emit a CGI `Status:` pseudo-header -> HTTP 201.
    Status =
        <<"#!/bin/sh\n"
          "printf 'Status: 201 Created\\r\\n'\n"
          "printf 'Content-Type: text/plain\\r\\n\\r\\n'\n"
          "printf 'created\\n'\n">>,
    StatusPath = filename:join(CgiBin, "status.sh"),
    ok = file:write_file(StatusPath, Status),
    ok = make_executable(StatusPath),
    ok.

%% chmod 0755. file:change_mode is the portable BEAM way to set the exec bit;
%% mod_cgi's is_executable/1 gate (os:find_executable/2) requires it.
make_executable(Path) ->
    file:change_mode(Path, 8#00755).

scenario(Name, Port, Req) ->
    {ok, Sock} = gen_tcp:connect({127, 0, 0, 1}, Port,
        [binary, {active, false}, {packet, raw}]),
    ok = gen_tcp:send(Sock, Req),
    Resp = recv_all_bin(Sock, <<>>),
    gen_tcp:close(Sock),
    io_lib:format("===BEGIN ~s===~n~s~n===END ~s===~n",
        [Name, normalize(Resp), Name]).

recv_all_bin(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 5000) of
        {ok, Data} -> recv_all_bin(Sock, <<Acc/binary, Data/binary>>);
        {error, closed} -> Acc;
        {error, _} -> Acc
    end.

%% Normalize volatile headers (Date/Server) to a fixed token; leave the status
%% line, Content-Type, the echoed CGI env, the stdin body, and chunk framing
%% byte-exact.
normalize(Bin) ->
    L = binary_to_list(Bin),
    Lines = string:split(L, "\r\n", all),
    Norm = [norm_line(Ln) || Ln <- Lines],
    lists:join("\n", Norm).

norm_line(Line) ->
    case string:lowercase(Line) of
        "date:" ++ _ -> "Date: <NORM>";
        "server:" ++ _ -> "Server: <NORM>";
        _ -> Line
    end.
