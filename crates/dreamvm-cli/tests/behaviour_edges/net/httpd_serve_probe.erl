%% httpd file-serving differential probe (DREAM vs C BEAM).
%%
%% Boots the inets `httpd` HTTP SERVER on a loopback port serving a hermetic
%% tempdir, then fires a sequence of raw `gen_tcp` HTTP/1.1 requests at it and
%% prints the normalized response bytes for each scenario. The SAME module runs
%% on DREAM (via the BootExecutor) and on C BEAM (via an escript that loads this
%% .beam and calls `run/1`); the two byte-streams are diffed.
%%
%% This exercises the full server socket stack: `gen_tcp:listen/2` + the httpd
%% acceptor loop + `{packet, http}` request-line/header parsing + `mod_get` /
%% `mod_head` / `mod_dir` + `file:open`/`file:read` serving + the in-VM
%% `gen_tcp` CLIENT (connect/send/recv) used to drive the requests.
%%
%% Volatile headers (Date, ETag, Last-Modified, Server) are normalized so the
%% diff is deterministic. Content-Length, Content-Type, status line, and the
%% body bytes are NOT normalized -- they are the contract under test.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/src/http_server/
%% (OTP 29.0.1 / inets-9.7): httpd_response.erl, mod_get.erl, mod_head.erl,
%% mod_dir.erl, httpd_file.erl, httpd_util.erl.
-module(httpd_serve_probe).
-export([run/1]).

%% Args: [RootDir, OutFile]. RootDir is the hermetic document root (created by
%% the caller); OutFile is where the normalized response bytes are written so
%% the Rust test can read them back without fighting stdout capture. Writing to
%% a file (rather than relying on the io server) makes the DREAM and C BEAM runs
%% capture-identical.
run([Root, OutFile]) when is_list(Root), is_list(OutFile) ->
    seed_files(Root),
    {ok, _Started} = application:ensure_all_started(inets),
    %% NOTE: bind_address is intentionally NOT pinned to {127,0,0,1}. A concrete
    %% bind_address makes `httpd:info/2` -> `httpd:child_name2info/1` call
    %% `inet:gethostbyaddr/1` (reverse DNS via the inet_gethost_native port
    %% program). Omitting it selects the `any` clause, which uses
    %% `inet:gethostname/0` instead -- no reverse-DNS port program. The server
    %% still listens on all interfaces, so a loopback connect reaches it. (See
    %% OTP httpd.erl child_name2info/1, lines 1477-1488.)
    {ok, Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-httpd-probe"},
        {server_root, Root},
        {document_root, Root},
        {mime_types, [
            {"html", "text/html"},
            {"htm", "text/html"},
            {"txt", "text/plain"}
        ]},
        {modules, [mod_get, mod_head, mod_dir]}
    ]),
    [{port, Port}] = httpd:info(Pid, [port]),
    true = is_integer(Port) andalso Port > 0,

    Blocks = [
        scenario(
            "GET_FILE_200",
            Port,
            "GET /index.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ),
        scenario(
            "GET_TXT_200",
            Port,
            "GET /data.txt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ),
        scenario(
            "GET_MISSING_404",
            Port,
            "GET /nope.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ),
        scenario(
            "HEAD_FILE",
            Port,
            "HEAD /index.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        ),
        scenario(
            "GET_DIR",
            Port,
            "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
    ],

    ok = file:write_file(OutFile, iolist_to_binary(Blocks)),
    %% NOTE: we intentionally do NOT call inets:stop(httpd, Pid) here. The
    %% serving contract is fully exercised by the requests above; stopping httpd
    %% is teardown noise. Leaving the instance up lets the boot driver return
    %% `ok` immediately (the VM tears the tree down at exit), which keeps the
    %% probe focused on the response bytes -- the thing under test.
    _ = Pid,
    io:format("HTTPD_PROBE_DONE~n", []),
    ok.

%% Seed two real files into the document root. Deterministic bytes so
%% Content-Length is stable across runs.
seed_files(Root) ->
    ok = file:write_file(
        filename:join(Root, "index.html"),
        <<"<html><body>hello dream</body></html>\n">>
    ),
    ok = file:write_file(
        filename:join(Root, "data.txt"),
        <<"plain text payload\n">>
    ),
    ok.

scenario(Name, Port, Req) ->
    {ok, Sock} = gen_tcp:connect(
        {127, 0, 0, 1},
        Port,
        [binary, {active, false}, {packet, raw}]
    ),
    ok = gen_tcp:send(Sock, Req),
    Resp = recv_all(Sock, <<>>),
    gen_tcp:close(Sock),
    io_lib:format("===BEGIN ~s===~n~s~n===END ~s===~n", [Name, normalize(Resp), Name]).

recv_all(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 5000) of
        {ok, Data} -> recv_all(Sock, <<Acc/binary, Data/binary>>);
        {error, Reason} when Acc =:= <<>> ->
            io:format(standard_error, "HTTPD_EMPTY_RECV ~p ~p~n", [?MODULE, Reason]),
            Acc;
        {error, closed} -> Acc;
        {error, _} -> Acc
    end.

%% Normalize the volatile headers to a fixed token; leave everything else
%% (status line, Content-Type, Content-Length, body) byte-exact.
normalize(Bin) ->
    L = binary_to_list(Bin),
    Lines = string:split(L, "\r\n", all),
    Norm = [norm_line(Ln) || Ln <- Lines],
    lists:join("\n", Norm).

norm_line(Line) ->
    case string:lowercase(Line) of
        "date:" ++ _ -> "Date: <NORM>";
        "etag:" ++ _ -> "ETag: <NORM>";
        "last-modified:" ++ _ -> "Last-Modified: <NORM>";
        "server:" ++ _ -> "Server: <NORM>";
        _ -> Line
    end.
