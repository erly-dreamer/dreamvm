%% httpd DEEP mod-chain differential probe (DREAM vs C BEAM).
%%
%% Sibling to `httpd_serve_probe` (static file serving). This probe boots the
%% inets `httpd` HTTP SERVER with the FULL request-processing mod chain wired up
%% and fires raw `gen_tcp` HTTP/1.1 requests that exercise each deeper mod:
%%
%%   mod_alias           -- URL rewrite ({alias, {Fake, Real}}) resolves to the
%%                          aliased document, served by mod_get.
%%   mod_esi             -- dynamic Erlang handler ({erl_script_alias, ...});
%%                          GET /cgi-bin/erl/Mod:Func streams a chunked response.
%%   mod_esi (status)    -- handler emitting a "status:" pseudo-header -> 201.
%%   mod_esi (input)     -- handler echoing the query string (Input plumbing).
%%   mod_esi (crash)     -- handler that raises -> httpd renders a 500 page.
%%   mod_range           -- a `Range:` header -> 206 Partial Content + the byte
%%                          range (+ Content-Range).
%%   mod_responsecontrol -- `If-Modified-Since:` equal to the file's own
%%                          Last-Modified -> 304 Not Modified (no body).
%%   mod_auth            -- a {directory, ...} protected with `{auth_type, plain}`
%%                          + an on-disk passwd file: no creds -> 401 + a
%%                          WWW-Authenticate challenge; valid Basic creds -> 200;
%%                          bad creds -> 401.
%%
%% The SAME .beam runs on DREAM (via the BootExecutor) and on C BEAM (via erl);
%% the two normalized byte-streams are diffed. Volatile headers
%% (Date/ETag/Last-Modified/Server) are folded to a token; status lines,
%% Content-Type, Content-Length/Content-Range, chunk framing, the
%% WWW-Authenticate challenge, and the body bytes are the contract under test.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/src/http_server/
%% (OTP 29.0.1 / inets-9.7): mod_esi.erl, mod_auth.erl, mod_auth_plain.erl,
%% mod_alias.erl, mod_range.erl, mod_responsecontrol.erl, httpd_response.erl.
-module(httpd_modchain_probe).
-export([run/1]).

%% Args: [Root, OutFile]. Root is a hermetic document root created by the caller;
%% OutFile is where the normalized response bytes are written (file rather than
%% stdout makes DREAM and C BEAM capture-identical).
run([Root, OutFile]) when is_list(Root), is_list(OutFile) ->
    seed_files(Root),
    PasswdFile = filename:join(Root, "passwd"),
    GroupFile = filename:join(Root, "group"),
    seed_auth(PasswdFile, GroupFile),
    AliasTarget = filename:join(Root, "aliased"),
    ok = file:make_dir(AliasTarget),
    ok = file:write_file(
        filename:join(AliasTarget, "page.html"),
        <<"<html><body>aliased page</body></html>\n">>
    ),

    {ok, _Started} = application:ensure_all_started(inets),
    ProtectedDir = filename:join(Root, "secret"),
    ok = file:make_dir(ProtectedDir),
    ok = file:write_file(
        filename:join(ProtectedDir, "classified.txt"),
        <<"top secret payload\n">>
    ),
    %% A directory with NO index file -> mod_dir emits an HTML listing.
    ListDir = filename:join(Root, "listme"),
    ok = file:make_dir(ListDir),
    ok = file:write_file(filename:join(ListDir, "a.txt"), <<"aaa\n">>),
    ok = file:write_file(filename:join(ListDir, "b.txt"), <<"bbb\n">>),
    %% A directory protected by `require_group` rather than `require_user`:
    %% bob is a member of the "admins" group in the on-disk group file.
    GroupDir = filename:join(Root, "grp"),
    ok = file:make_dir(GroupDir),
    ok = file:write_file(
        filename:join(GroupDir, "g.txt"),
        <<"group only payload\n">>
    ),

    {ok, Pid} = inets:start(httpd, [
        {port, 0},
        {server_name, "dream-httpd-modchain"},
        {server_root, Root},
        {document_root, Root},
        {mime_types, [
            {"html", "text/html"},
            {"htm", "text/html"},
            {"txt", "text/plain"}
        ]},
        %% URL rewrite: /pages/* -> AliasTarget/*
        {alias, {"/pages", AliasTarget}},
        %% Dynamic Erlang handlers.
        {erl_script_alias, {"/cgi-bin/erl", [httpd_esi_callbacks]}},
        %% Basic-auth-protected directory (plain on-disk passwd/group files).
        {directory, {ProtectedDir, [
            {auth_type, plain},
            {auth_name, "DreamSecret"},
            {auth_user_file, PasswdFile},
            {auth_group_file, GroupFile},
            {require_user, ["alice"]}
        ]}},
        %% A second protected directory gated by group membership.
        {directory, {GroupDir, [
            {auth_type, plain},
            {auth_name, "DreamGroup"},
            {auth_user_file, PasswdFile},
            {auth_group_file, GroupFile},
            {require_group, ["admins"]}
        ]}},
        %% Order matters: mod_alias resolves the path, mod_auth gates it,
        %% mod_responsecontrol/mod_range act on conditional GETs, then
        %% mod_dir lists index-less directories, then mod_get/mod_head serve
        %% files. mod_esi short-circuits via the script alias. mod_dir is placed
        %% BEFORE mod_get so a directory request renders the HTML index listing
        %% (mod_get would otherwise return 403 from file:open/2 -> eisdir).
        {modules, [
            mod_alias,
            mod_auth,
            mod_esi,
            mod_responsecontrol,
            mod_range,
            mod_dir,
            mod_get,
            mod_head
        ]}
    ]),
    [{port, Port}] = httpd:info(Pid, [port]),
    true = is_integer(Port) andalso Port > 0,

    %% Capture the real Last-Modified of index.html so the If-Modified-Since
    %% request below can match it exactly and force a deterministic 304. Both
    %% VMs read the same on-disk mtime, so the value is identical per run.
    LastMod = last_modified_of(Port, "/index.html"),

    %% Basic auth: base64("alice:wonderland") and a bad one.
    GoodCreds = base64:encode_to_string("alice:wonderland"),
    BadCreds = base64:encode_to_string("alice:wrongpass"),
    %% Group-auth: bob is a member of "admins"; alice is not.
    GroupCreds = base64:encode_to_string("bob:builder"),
    NonGroupCreds = base64:encode_to_string("alice:wonderland"),

    Blocks = [
        scenario("ALIAS_REWRITE", Port,
            "GET /pages/page.html HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
        scenario("ESI_HELLO", Port,
            "GET /cgi-bin/erl/httpd_esi_callbacks:hello HTTP/1.1\r\n"
            "Host: localhost\r\nConnection: close\r\n\r\n"),
        scenario("ESI_INPUT", Port,
            "GET /cgi-bin/erl/httpd_esi_callbacks:with_input?name=dream HTTP/1.1\r\n"
            "Host: localhost\r\nConnection: close\r\n\r\n"),
        scenario("ESI_STATUS_201", Port,
            "GET /cgi-bin/erl/httpd_esi_callbacks:set_status HTTP/1.1\r\n"
            "Host: localhost\r\nConnection: close\r\n\r\n"),
        scenario("ESI_CRASH_500", Port,
            "GET /cgi-bin/erl/httpd_esi_callbacks:crash HTTP/1.1\r\n"
            "Host: localhost\r\nConnection: close\r\n\r\n"),
        scenario("RANGE_206", Port,
            "GET /data.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Range: bytes=0-4\r\nConnection: close\r\n\r\n"),
        %% mod_range: a SUFFIX range (last N bytes). Content-Range bytes=16-20/21.
        scenario("RANGE_SUFFIX_206", Port,
            "GET /ranges.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Range: bytes=-5\r\nConnection: close\r\n\r\n"),
        %% mod_range: an OPEN range (offset to end). Content-Range bytes=15-20/21.
        scenario("RANGE_OPEN_206", Port,
            "GET /ranges.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Range: bytes=15-\r\nConnection: close\r\n\r\n"),
        %% mod_range: a MULTI range -> multipart/byteranges with boundary parts.
        scenario("RANGE_MULTI_206", Port,
            "GET /ranges.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Range: bytes=0-3,8-11\r\nConnection: close\r\n\r\n"),
        %% mod_range: an UNSATISFIABLE range -> 416 + error page (no body bytes).
        scenario("RANGE_UNSAT_416", Port,
            "GET /ranges.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Range: bytes=999-1099\r\nConnection: close\r\n\r\n"),
        %% mod_esi: dump the STABLE ESI Env keys (script-environment contract).
        scenario("ESI_ENV", Port,
            "GET /cgi-bin/erl/httpd_esi_callbacks:dump_env?a=1&b=2 HTTP/1.1\r\n"
            "Host: localhost\r\nConnection: close\r\n\r\n"),
        %% mod_esi: a POST whose entity body becomes the handler Input.
        scenario("ESI_POST", Port,
            "POST /cgi-bin/erl/httpd_esi_callbacks:post_input HTTP/1.1\r\n"
            "Host: localhost\r\nContent-Length: 9\r\n"
            "Content-Type: application/x-www-form-urlencoded\r\n"
            "Connection: close\r\n\r\nkey=value"),
        scenario("IF_MODIFIED_304", Port,
            "GET /index.html HTTP/1.1\r\nHost: localhost\r\n"
            "If-Modified-Since: " ++ LastMod ++ "\r\nConnection: close\r\n\r\n"),
        scenario("AUTH_NO_CREDS_401", Port,
            "GET /secret/classified.txt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
        scenario("AUTH_GOOD_200", Port,
            "GET /secret/classified.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Authorization: Basic " ++ GoodCreds ++ "\r\nConnection: close\r\n\r\n"),
        scenario("AUTH_BAD_401", Port,
            "GET /secret/classified.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Authorization: Basic " ++ BadCreds ++ "\r\nConnection: close\r\n\r\n"),
        %% mod_auth require_group: bob (a member of "admins") is admitted.
        scenario("AUTH_GROUP_200", Port,
            "GET /grp/g.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Authorization: Basic " ++ GroupCreds ++ "\r\nConnection: close\r\n\r\n"),
        %% mod_auth require_group: alice authenticates but is NOT in "admins" ->
        %% 401 (valid password, failed group authorization).
        scenario("AUTH_GROUP_DENIED_401", Port,
            "GET /grp/g.txt HTTP/1.1\r\nHost: localhost\r\n"
            "Authorization: Basic " ++ NonGroupCreds ++ "\r\nConnection: close\r\n\r\n"),
        %% mod_dir: a directory with no index file -> HTML index listing. The
        %% volatile per-entry Last-modified date + Size columns are folded by the
        %% normalizer; the structure, links, and MIME column are the contract.
        scenario("DIR_LISTING", Port,
            "GET /listme/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    ],

    ok = file:write_file(OutFile, iolist_to_binary(Blocks)),
    _ = Pid,
    io:format("HTTPD_MODCHAIN_DONE~n", []),
    ok.

%% Deterministic document-root files.
seed_files(Root) ->
    ok = file:write_file(
        filename:join(Root, "index.html"),
        <<"<html><body>hello dream</body></html>\n">>
    ),
    ok = file:write_file(
        filename:join(Root, "data.txt"),
        <<"plain text payload\n">>
    ),
    %% A 21-byte file (0-20) with distinct bytes per offset so multi-range,
    %% suffix, open, and unsatisfiable-range responses are byte-checkable.
    ok = file:write_file(
        filename:join(Root, "ranges.txt"),
        <<"0123456789abcdefghij\n">>
    ),
    ok.

%% Plain on-disk passwd/group files in the mod_auth_plain format:
%% passwd lines are "User:Password"; group lines are "GroupName: user1 user2".
%% (See mod_auth_plain:parse_passwd/3 and parse_group/3.)
seed_auth(PasswdFile, GroupFile) ->
    ok = file:write_file(PasswdFile, <<"alice:wonderland\nbob:builder\n">>),
    ok = file:write_file(GroupFile, <<"users: alice\nadmins: bob\n">>),
    ok.

%% Issue a GET and pull the raw (un-normalized) Last-Modified header value so it
%% can be replayed verbatim in an If-Modified-Since request.
last_modified_of(Port, Path) ->
    Req = "GET " ++ Path ++ " HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    {ok, Sock} = gen_tcp:connect({127, 0, 0, 1}, Port,
        [binary, {active, false}, {packet, raw}]),
    ok = gen_tcp:send(Sock, Req),
    Resp = recv_all_bin(Sock, <<>>),
    gen_tcp:close(Sock),
    Lines = string:split(binary_to_list(Resp), "\r\n", all),
    find_last_modified(Lines).

find_last_modified([Line | Rest]) ->
    case string:lowercase(Line) of
        "last-modified:" ++ _ ->
            %% Return the value with leading whitespace stripped.
            [_Name, Value] = string:split(Line, ":", leading),
            string:trim(Value, leading);
        _ ->
            find_last_modified(Rest)
    end;
find_last_modified([]) ->
    %% No Last-Modified -> use an epoch date (will not produce a 304, but keeps
    %% the request well-formed; the diff will still match across VMs).
    "Thu, 01 Jan 1970 00:00:00 GMT".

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
        {error, Reason} when Acc =:= <<>> ->
            io:format(standard_error, "HTTPD_EMPTY_RECV ~p ~p~n", [?MODULE, Reason]),
            Acc;
        {error, closed} -> Acc;
        {error, _} -> Acc
    end.

%% Normalize volatile headers to a fixed token; leave status line,
%% Content-Type, Content-Length, Content-Range, WWW-Authenticate, chunk
%% framing, and body bytes byte-exact.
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
        _ -> fold_body_dates(Line)
    end.

%% The mod_dir HTML listing embeds a per-entry "Last modified" timestamp in the
%% body (format `DD-Mon-YYYY HH:MM`, fixed width). The value reflects each file's
%% on-disk mtime, which differs between the DREAM and C BEAM runs (separate temp
%% dirs created microseconds apart) -- but the byte LENGTH is constant, so
%% Content-Length stays stable. Fold the date value (not its width) to a fixed
%% token so the listing's structure, links, and MIME column remain the contract.
fold_body_dates(Line) ->
    re:replace(
        Line,
        "\\d{2}-[A-Z][a-z]{2}-\\d{4} \\d{2}:\\d{2}",
        "<MTIME-NORM>",
        [global, {return, list}]
    ).
