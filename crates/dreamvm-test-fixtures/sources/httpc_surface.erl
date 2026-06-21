%% httpc_surface.erl -- deep differential probe of the httpc HTTP client.
%%
%% Drives httpc:request through GET/POST/PUT/HEAD/DELETE, the
%% {{Version, Code, Reason}, Headers, Body} result shape, the request-with-
%% headers/content-type/body form, query strings, custom request headers,
%% the body_format option (string vs binary), the full_result option, the
%% async {sync,false} form, content-length and chunked transfer-encoding
%% bodies, the {timeout,_} -> {error, timeout} contract, and the
%% {error, Reason} shapes for connection-refused.
%%
%% Discipline: every httpc result is matched against the EXACT value C BEAM
%% produces (verified by running this fixture under the mise-pinned OTP via
%% `erl` before committing). A divergence makes the in-fixture pattern-match
%% fail with a descriptive error/1, which crashes run/0; the Rust harness then
%% reports the apply as failed. A pass means DREAM matched C BEAM byte-for-byte
%% on every assertion.
%%
%% The responder is a hand-rolled gen_tcp HTTP/1.1 server we fully control --
%% NO httpd, NO file system, NO directory-403 noise. Each connection gets one
%% deterministic response keyed off the request line, then the connection
%% closes (Connection: close) so the body framing is unambiguous.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/ (OTP 29.0.1 / inets-9.7).
-module(httpc_surface).
-export([run/0]).

run() ->
    {ok, _} = application:ensure_all_started(inets),
    {ok, ListenSock} = gen_tcp:listen(0, [
        binary, {active, false}, {reuseaddr, true}, {packet, 0}
    ]),
    {ok, Port} = inet:port(ListenSock),
    Self = self(),
    spawn(fun() -> accept_loop(ListenSock, Self) end),

    Base = "http://127.0.0.1:" ++ integer_to_list(Port),

    ok = t_get_200(Base),
    ok = t_get_body_format_binary(Base),
    ok = t_head(Base),
    ok = t_post(Base),
    ok = t_put(Base),
    ok = t_delete(Base),
    ok = t_query_string(Base),
    ok = t_request_header(Base),
    ok = t_full_result(Base),
    ok = t_chunked(Base),
    ok = t_404(Base),
    ok = t_async(Base),
    ok = t_timeout(Base),
    ok = t_conn_refused(),

    io:format("httpc_surface: PASS (all httpc surface assertions matched)~n"),
    ok.

%% ----------------------------------------------------------------------------
%% Assertions -- each matches the EXACT C BEAM result.
%% ----------------------------------------------------------------------------

%% GET / -> 200 OK, default body_format=string (body is a list).
t_get_200(Base) ->
    Url = Base ++ "/hello",
    {ok, {{"HTTP/1.1", 200, "OK"}, Headers, Body}} =
        httpc:request(get, {Url, []}, [], []),
    "Hello, world!" = Body,
    "13" = proplists:get_value("content-length", Headers),
    "text/plain" = proplists:get_value("content-type", Headers),
    ok.

%% body_format=binary -> Body is a binary.
t_get_body_format_binary(Base) ->
    Url = Base ++ "/hello",
    {ok, {{"HTTP/1.1", 200, "OK"}, _Headers, Body}} =
        httpc:request(get, {Url, []}, [], [{body_format, binary}]),
    <<"Hello, world!">> = Body,
    ok.

%% HEAD -> 200, empty body, content-length header present.
t_head(Base) ->
    Url = Base ++ "/hello",
    {ok, {{"HTTP/1.1", 200, "OK"}, Headers, Body}} =
        httpc:request(head, {Url, []}, [], []),
    [] = Body,
    "13" = proplists:get_value("content-length", Headers),
    ok.

%% POST with content-type + body -> 201 Created, echoed length.
t_post(Base) ->
    Url = Base ++ "/echo",
    ReqBody = "ping-payload",
    {ok, {{"HTTP/1.1", 201, "Created"}, _Headers, Body}} =
        httpc:request(post, {Url, [], "text/plain", ReqBody}, [], []),
    "got:12" = Body,
    ok.

%% PUT with content-type + body -> 200 OK, server echoes the body length.
%% Exercises the request-serialisation path for an idempotent body method
%% (httpc_request:send must emit the PUT request line + content-length + body).
t_put(Base) ->
    Url = Base ++ "/res",
    ReqBody = "putbody",
    {ok, {{"HTTP/1.1", 200, "OK"}, _Headers, Body}} =
        httpc:request(put, {Url, [], "text/plain", ReqBody}, [], []),
    "put-got:7" = Body,
    ok.

%% DELETE -> 204 No Content, empty body.
t_delete(Base) ->
    Url = Base ++ "/item",
    {ok, {{"HTTP/1.1", 204, "No Content"}, _Headers, Body}} =
        httpc:request(delete, {Url, [], "text/plain", ""}, [], []),
    [] = Body,
    ok.

%% Query string -> httpc sends the raw "?a=1&b=two" target verbatim in the
%% request line; the responder keys off the full target and answers "q-ok".
t_query_string(Base) ->
    Url = Base ++ "/q?a=1&b=two",
    {ok, {{"HTTP/1.1", 200, "OK"}, _Headers, Body}} =
        httpc:request(get, {Url, []}, [], []),
    "q-ok" = Body,
    ok.

%% Custom request header -> the {Url, Headers} request form serialises the
%% caller's header into the wire request. The responder looks for the
%% lowercased "x-custom: myval" line and answers "yes".
t_request_header(Base) ->
    Url = Base ++ "/hdr",
    {ok, {{"HTTP/1.1", 200, "OK"}, _Headers, Body}} =
        httpc:request(get, {Url, [{"X-Custom", "myval"}]}, [], []),
    "yes" = Body,
    ok.

%% full_result=false -> {ok, {StatusCode, Body}} two-tuple shape.
t_full_result(Base) ->
    Url = Base ++ "/hello",
    {ok, {200, Body}} =
        httpc:request(get, {Url, []}, [], [{full_result, false}]),
    "Hello, world!" = Body,
    ok.

%% chunked transfer-encoding -> decoded body, no transfer-encoding header
%% in the surfaced Headers (httpc dechunks and strips it).
t_chunked(Base) ->
    Url = Base ++ "/chunked",
    {ok, {{"HTTP/1.1", 200, "OK"}, Headers, Body}} =
        httpc:request(get, {Url, []}, [], []),
    "Wikipedia in\r\n\r\nchunks." = Body,
    undefined = proplists:get_value("transfer-encoding", Headers),
    ok.

%% 404 with a body -> still {ok, ...}, status 404.
t_404(Base) ->
    Url = Base ++ "/missing",
    {ok, {{"HTTP/1.1", 404, "Not Found"}, _Headers, Body}} =
        httpc:request(get, {Url, []}, [], []),
    "nope" = Body,
    ok.

%% Async form: {sync,false} -> {ok, RequestId}; result via {http, {Id, Result}}.
%% NB: the async result body is a BINARY even though body_format defaults to
%% `string`. httpc only runs maybe_format_body/2 (httpc.erl:1340) on the
%% SYNCHRONOUS answer path; for {sync,false} the {http, {Id, Result}} message
%% carries the raw parsed binary body straight from httpc_handler, untouched by
%% the body_format conversion. (C BEAM verified, OTP 29.0.1 / inets-9.7.)
t_async(Base) ->
    Url = Base ++ "/hello",
    {ok, RequestId} =
        httpc:request(get, {Url, []}, [], [{sync, false}]),
    receive
        {http, {RequestId, Result}} ->
            {{"HTTP/1.1", 200, "OK"}, _Headers, <<"Hello, world!">>} = Result,
            ok
    after 10000 ->
        error(async_timeout)
    end.

%% Request timeout: the responder for /slow sleeps well past the 500ms
%% {timeout, _} budget; httpc must abandon the in-flight request and surface
%% the bare {error, timeout} tuple (NOT failed_connect -- the connect
%% succeeded; the RESPONSE was late). C BEAM verified, OTP 29.0.1.
t_timeout(Base) ->
    Url = Base ++ "/slow",
    {error, timeout} = httpc:request(get, {Url, []}, [{timeout, 500}], []),
    ok.

%% Connection refused -> {error, {failed_connect, _}} (no listener on that port).
t_conn_refused() ->
    %% Bind+close a listener to grab a definitely-free port, then target it.
    {ok, L} = gen_tcp:listen(0, [{active, false}]),
    {ok, DeadPort} = inet:port(L),
    gen_tcp:close(L),
    Url = "http://127.0.0.1:" ++ integer_to_list(DeadPort) ++ "/x",
    {error, Reason} = httpc:request(get, {Url, []}, [{connect_timeout, 2000}], []),
    %% OTP shape: {failed_connect, [{to_address,{Host,Port}}, {Inet, [...], econnrefused}]}
    {failed_connect, _Info} = Reason,
    ok.

%% ----------------------------------------------------------------------------
%% Controlled HTTP/1.1 responder.
%% ----------------------------------------------------------------------------

accept_loop(ListenSock, Parent) ->
    case gen_tcp:accept(ListenSock, 30000) of
        {ok, Sock} ->
            spawn(fun() -> serve(Sock) end),
            accept_loop(ListenSock, Parent);
        {error, _} ->
            ok
    end.

serve(Sock) ->
    %% Read the request line + headers (until CRLFCRLF). For POST we also need
    %% the body; we read whatever is buffered along with the headers, which is
    %% enough since httpc sends the whole request in one shot for these sizes.
    ok = inet:setopts(Sock, [{active, false}]),
    Req = read_request(Sock, <<>>),
    Method = method_of(Req),
    Target = target_of(Req),
    Response = route(Method, Target, Req),
    gen_tcp:send(Sock, Response),
    gen_tcp:close(Sock).

read_request(Sock, Acc) ->
    case binary:match(Acc, <<"\r\n\r\n">>) of
        nomatch ->
            case gen_tcp:recv(Sock, 0, 30000) of
                {ok, Data} -> read_request(Sock, <<Acc/binary, Data/binary>>);
                {error, _} -> Acc
            end;
        {_, _} ->
            Acc
    end.

method_of(Req) ->
    [Line | _] = binary:split(Req, <<"\r\n">>),
    [M | _] = binary:split(Line, <<" ">>),
    M.

target_of(Req) ->
    [Line | _] = binary:split(Req, <<"\r\n">>),
    case binary:split(Line, <<" ">>, [global]) of
        [_M, T | _] -> T;
        _ -> <<"/">>
    end.

%% route(Method, Target, Req) -> iolist response bytes.
route(<<"HEAD">>, <<"/hello">>, _Req) ->
    %% HEAD: headers identical to GET /hello, but NO body.
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: 13\r\n">>,
     <<"connection: close\r\n\r\n">>];
route(<<"GET">>, <<"/hello">>, _Req) ->
    Body = <<"Hello, world!">>,
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: 13\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Body];
route(<<"POST">>, <<"/echo">>, Req) ->
    %% Reply 201 with "got:<N>" where N is the request body length.
    Body = post_body(Req),
    Len = byte_size(Body),
    Resp = <<"got:", (integer_to_binary(Len))/binary>>,
    [<<"HTTP/1.1 201 Created\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: ", (integer_to_binary(byte_size(Resp)))/binary, "\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Resp];
route(<<"PUT">>, <<"/res">>, Req) ->
    %% Reply 200 with "put-got:<N>" where N is the request body length.
    Body = post_body(Req),
    Resp = <<"put-got:", (integer_to_binary(byte_size(Body)))/binary>>,
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: ", (integer_to_binary(byte_size(Resp)))/binary, "\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Resp];
route(<<"DELETE">>, <<"/item">>, _Req) ->
    [<<"HTTP/1.1 204 No Content\r\n">>,
     <<"connection: close\r\n\r\n">>];
route(<<"GET">>, <<"/q?a=1&b=two">>, _Req) ->
    %% The full query-string target arrives verbatim in the request line.
    Body = <<"q-ok">>,
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: 4\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Body];
route(<<"GET">>, <<"/hdr">>, Req) ->
    %% Echo whether the caller's custom request header reached the wire.
    Lower = string:lowercase(Req),
    Body = case binary:match(Lower, <<"x-custom: myval">>) of
               nomatch -> <<"no">>;
               _ -> <<"yes">>
           end,
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: ", (integer_to_binary(byte_size(Body)))/binary, "\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Body];
route(<<"GET">>, <<"/slow">>, _Req) ->
    %% Sleep past the client's request timeout, then (futilely) reply. The
    %% client has already given up; this just keeps the responder honest.
    timer:sleep(3000),
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: 4\r\n">>,
     <<"connection: close\r\n\r\n">>,
     <<"late">>];
route(<<"GET">>, <<"/chunked">>, _Req) ->
    %% Classic RFC chunked example payload "Wikipedia in\r\n\r\nchunks."
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"transfer-encoding: chunked\r\n">>,
     <<"connection: close\r\n\r\n">>,
     <<"4\r\nWiki\r\n">>,
     <<"5\r\npedia\r\n">>,
     <<"E\r\n in\r\n\r\nchunks.\r\n">>,
     <<"0\r\n\r\n">>];
route(<<"GET">>, <<"/missing">>, _Req) ->
    Body = <<"nope">>,
    [<<"HTTP/1.1 404 Not Found\r\n">>,
     <<"content-type: text/plain\r\n">>,
     <<"content-length: 4\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Body];
route(_M, _T, _Req) ->
    [<<"HTTP/1.1 500 Internal Server Error\r\n">>,
     <<"content-length: 0\r\n">>,
     <<"connection: close\r\n\r\n">>].

post_body(Req) ->
    case binary:split(Req, <<"\r\n\r\n">>) of
        [_Head, Body] -> Body;
        _ -> <<>>
    end.
