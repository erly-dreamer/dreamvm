%% Deep differential probe of the httpc HTTP client.
%%
%% Where httpc_surface.erl proves the basic request/response surface
%% (GET/POST/HEAD/DELETE, body_format, full_result, the sync/async shapes,
%% chunked dechunk), this fixture drives the BEHAVIOURS that layer on top of a
%% single round-trip and are the likeliest places for the gen_tcp/ssl substrate
%% beneath OTP's inets bytecode to diverge from C BEAM:
%%
%%   * autoredirect: 301/302/303/307/308 following, the method+body rules per
%%     status (303 demotes POST to GET and drops the body; 307/308 preserve
%%     both), relative-Location resolution, the no-error redirect cap (OTP does
%%     NOT error on a redirect loop; it surfaces the final redirect response),
%%     and autoredirect=false surfacing the 3xx directly.
%%   * cookies: set_options({cookies,enabled}), a Set-Cookie response stored and
%%     resent on the next request to the same domain (OTP's $Version=0/$Path=/
%%     Netscape wire form), which_cookies/0, reset_cookies/0.
%%   * streaming: {stream, self} -> stream_start/stream/stream_end async msgs;
%%     {stream, {self, once}} -> the 4-tuple stream_start carrying the handler
%%     pid + stream_next/1 pull. stream_start headers keep transfer-encoding;
%%     stream_end headers replace it with a synthesized content-length.
%%   * async cancel: {sync,false} -> {ok, RequestId}; cancel_request/1 -> ok.
%%   * keep-alive: an available session reuses one connection (the responder's
%%     per-connection counter proves it: body1="resp-0", body2="resp-1").
%%   * profiles: inets:start(httpc, [{profile, P}]); per-profile set_options/2 +
%%     get_options/2; httpc:request/5 against the profile.
%%   * get_options/1 default values (max_sessions=2, keep_alive_timeout=120000).
%%   * content-encoding: gzip -> httpc does NOT auto-decompress; the raw gzip
%%     bytes are surfaced with content-encoding preserved.
%%
%% Discipline: every result is matched against the EXACT value OTP 29.0.5 /
%% inets-9.7.1 produces, verified by running the same scenarios under the
%% mise-pinned `erl`/escript before committing (see the lane oracles). A
%% divergence makes an in-fixture pattern-match fail, crashing run/0; the Rust
%% harness then reports the boot apply as failed and panics the test.
%%
%% The responder is a hand-rolled gen_tcp HTTP/1.1 server we fully control. It
%% supports BOTH connection styles: routes that send `connection: close` get a
%% fresh connection each time; the keep-alive route omits it and loops on the
%% same socket so connection reuse is observable.
%%
%% OTP source authority: lib/inets/ in the pinned OTP 29.0.5 source.
-module(httpc_client_deep).
-export([run/0]).

run() ->
    {ok, _} = application:ensure_all_started(inets),
    ok = httpc:set_options([{cookies, enabled}]),
    {ok, ListenSock} = gen_tcp:listen(0, [
        binary, {active, false}, {reuseaddr, true}, {packet, 0}
    ]),
    {ok, Port} = inet:port(ListenSock),
    spawn(fun() -> accept_loop(ListenSock) end),
    Base = "http://127.0.0.1:" ++ integer_to_list(Port),

    ok = t_redirect_303_post_to_get(Base),
    ok = t_redirect_307_preserves_post(Base),
    ok = t_redirect_301_get(Base),
    ok = t_redirect_308_preserves_post(Base),
    ok = t_redirect_302_post_to_get(Base),
    ok = t_redirect_absolute_location(Base),
    ok = t_redirect_head(Base),
    ok = t_autoredirect_false(Base),
    ok = t_redirect_loop_no_error(Base),
    ok = t_cookie_store_and_resend(Base),
    ok = t_stream_self(Base),
    ok = t_stream_self_once(Base),
    ok = t_async_cancel(Base),
    ok = t_keepalive_reuse(Base, Port),
    ok = t_gzip_not_decompressed(Base),
    ok = t_get_options_defaults(),
    ok = t_profile(Base),

    io:format("httpc_client_deep: PASS (all deep httpc assertions matched)~n"),
    ok.

%% ----------------------------------------------------------------------------
%% Redirects.
%% ----------------------------------------------------------------------------

%% 303 See Other: a POST is re-issued as a GET to Location, the body dropped.
%% Responder's /landed distinguishes GET vs POST in the body, so a match on
%% "landed-GET" proves the method was demoted.
t_redirect_303_post_to_get(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(post, {Base ++ "/r303", [], "text/plain", "origbody"}, [], []),
    "landed-GET" = Body,
    ok.

%% 307 Temporary Redirect: method AND body preserved -> re-issued as POST.
t_redirect_307_preserves_post(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(post, {Base ++ "/r307", [], "text/plain", "keepbody"}, [], []),
    "landed-POST" = Body,
    ok.

%% 308 Permanent Redirect: same method/body preservation as 307.
t_redirect_308_preserves_post(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(post, {Base ++ "/r308", [], "text/plain", "keepbody"}, [], []),
    "landed-POST" = Body,
    ok.

%% 301 Moved Permanently on a GET: followed; relative Location "/landed".
t_redirect_301_get(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(get, {Base ++ "/r301", []}, [], []),
    "landed-GET" = Body,
    ok.

%% 302 Found on a POST: OTP demotes the method to GET and drops the body (the
%% historical browser-compat rule for 301/302, distinct from 307/308). A match
%% on "landed-GET" proves the demotion.
t_redirect_302_post_to_get(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(post, {Base ++ "/r302p", [], "text/plain", "b"}, [], []),
    "landed-GET" = Body,
    ok.

%% Absolute Location (full scheme://host:port/path) is resolved, not just a
%% relative path. The responder's /rabs points at its own absolute /landed.
t_redirect_absolute_location(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(get, {Base ++ "/rabs", []}, [], []),
    "landed-GET" = Body,
    ok.

%% HEAD on a 301: followed; the landing's body is empty (HEAD semantics).
t_redirect_head(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, Body}} =
        httpc:request(head, {Base ++ "/r301", []}, [], []),
    [] = Body,
    ok.

%% autoredirect=false: surface the 302 itself, Location header intact, no follow.
t_autoredirect_false(Base) ->
    {ok, {{"HTTP/1.1", 302, "Found"}, Headers, Body}} =
        httpc:request(get, {Base ++ "/r302", []}, [{autoredirect, false}], []),
    "/landed" = proplists:get_value("location", Headers),
    [] = Body,
    ok.

%% Redirect loop: OTP does NOT return {error, _}; it follows up to the internal
%% redirect cap then surfaces the LAST redirect response as {ok, 3xx}. The
%% responder's /loop points at itself.
t_redirect_loop_no_error(Base) ->
    {ok, {{"HTTP/1.1", 302, "Found"}, Headers, _Body}} =
        httpc:request(get, {Base ++ "/loop", []}, [], []),
    "/loop" = proplists:get_value("location", Headers),
    ok.

%% ----------------------------------------------------------------------------
%% Cookies.
%% ----------------------------------------------------------------------------

%% A Set-Cookie response is stored; the next request to the same domain carries
%% the cookie in OTP's Netscape wire form. The responder's /cookie_check looks
%% for "foo=bar" in the Cookie header and answers "yes"/"no" accordingly, so a
%% match on "yes" proves the resend. which_cookies/0 surfaces the stored cookie;
%% reset_cookies/0 empties the session store.
t_cookie_store_and_resend(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H1, "ok"}} =
        httpc:request(get, {Base ++ "/cookie_set", []}, [], []),
    %% The cookie is in the session store keyed on host 127.0.0.1.
    [{session_cookies, Stored}] = httpc:which_cookies(),
    true = lists:any(
        fun(C) when is_tuple(C) ->
            L = tuple_to_list(C),
            lists:member("foo", L) andalso lists:member("bar", L);
           (_) -> false
        end, Stored),
    %% Next request to the same domain -> cookie resent.
    {ok, {{"HTTP/1.1", 200, "OK"}, _H2, "yes"}} =
        httpc:request(get, {Base ++ "/cookie_check", []}, [], []),
    ok = httpc:reset_cookies(),
    [{session_cookies, []}] = httpc:which_cookies(),
    ok.

%% ----------------------------------------------------------------------------
%% Streaming.
%% ----------------------------------------------------------------------------

%% {stream, self}: stream_start (3-tuple, headers keep transfer-encoding),
%% stream parts (dechunked binary), stream_end (headers swap transfer-encoding
%% for a synthesized content-length).
t_stream_self(Base) ->
    {ok, ReqId} =
        httpc:request(get, {Base ++ "/stream", []}, [], [{sync, false}, {stream, self}]),
    StartHdrs = receive {http, {ReqId, stream_start, H0}} -> H0
                after 10000 -> error(stream_start_timeout) end,
    "chunked" = proplists:get_value("transfer-encoding", StartHdrs),
    Body = collect_stream(ReqId, []),
    <<"part1part2">> = Body,
    ok.

collect_stream(ReqId, Acc) ->
    receive
        {http, {ReqId, stream, Part}} ->
            collect_stream(ReqId, [Part | Acc]);
        {http, {ReqId, stream_end, EndHdrs}} ->
            %% transfer-encoding gone, content-length synthesized post-dechunk.
            undefined = proplists:get_value("transfer-encoding", EndHdrs),
            "10" = proplists:get_value("content-length", EndHdrs),
            iolist_to_binary(lists:reverse(Acc))
    after 10000 ->
        error(stream_timeout)
    end.

%% {stream, {self, once}}: stream_start is a 4-tuple carrying the handler pid;
%% each part is pulled with stream_next(Pid).
t_stream_self_once(Base) ->
    {ok, ReqId} =
        httpc:request(get, {Base ++ "/stream", []}, [], [{sync, false}, {stream, {self, once}}]),
    Pid = receive
              {http, {ReqId, stream_start, _H, P}} when is_pid(P) -> P
          after 10000 -> error(once_start_timeout)
          end,
    ok = httpc:stream_next(Pid),
    Body = collect_once(ReqId, Pid, []),
    <<"part1part2">> = Body,
    ok.

collect_once(ReqId, Pid, Acc) ->
    receive
        {http, {ReqId, stream, Part}} ->
            ok = httpc:stream_next(Pid),
            collect_once(ReqId, Pid, [Part | Acc]);
        {http, {ReqId, stream_end, _EndHdrs}} ->
            iolist_to_binary(lists:reverse(Acc))
    after 10000 ->
        error(once_timeout)
    end.

%% ----------------------------------------------------------------------------
%% Async cancel.
%% ----------------------------------------------------------------------------

%% {sync,false} returns {ok, RequestId}; cancel_request/1 returns ok.
t_async_cancel(Base) ->
    {ok, RequestId} =
        httpc:request(get, {Base ++ "/hello", []}, [], [{sync, false}]),
    ok = httpc:cancel_request(RequestId),
    ok.

%% ----------------------------------------------------------------------------
%% Keep-alive.
%% ----------------------------------------------------------------------------

%% Two sequential requests to a keep-alive route reuse the same connection: the
%% responder loops on one socket with a per-connection counter, so the first
%% body is "resp-0" and the second "resp-1". A fresh connection per request
%% would yield "resp-0" twice.
t_keepalive_reuse(Base, Port) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, _H1, "resp-0"}} =
        httpc:request(get, {Base ++ "/ka", []}, [], []),
    %% OTP 29.0.5 httpc_handler:answer_request/3 sends the response before
    %% publishing session availability. Synchronize with that publication,
    %% rather than assuming the handler completes before this caller runs.
    %% which_sessions/0 exposes the tuple in httpc_internal.hrl:session.
    Deadline = erlang:monotonic_time(millisecond) + 30000,
    {Good, [], []} = httpc:which_sessions(),
    [Session] = [S || S = {session, {{Host, SessionPort}, _Handler},
                          false, http, _Socket, _SocketType, _QueueLength,
                          keep_alive, _Available} <- Good,
                     Host =:= "127.0.0.1", SessionPort =:= Port],
    {session, SessionId, false, http, _, _, _, keep_alive, Available} = Session,
    ok = wait_keepalive_available(SessionId, Available, Deadline),
    {ok, {{"HTTP/1.1", 200, "OK"}, _H2, "resp-1"}} =
        httpc:request(get, {Base ++ "/ka", []}, [], []),
    ok.

%% The readiness wait shares the responder's existing 30000 ms receive bound.
%% Retain the original handler identity so another connection cannot satisfy it.
wait_keepalive_available(_SessionId, true, Deadline) ->
    true = erlang:monotonic_time(millisecond) < Deadline,
    ok;
wait_keepalive_available(SessionId, false, Deadline) ->
    true = erlang:monotonic_time(millisecond) < Deadline,
    erlang:yield(),
    {Good, [], []} = httpc:which_sessions(),
    [Session] = [S || S = {session, Id, _, _, _, _, _, _, _} <- Good,
                     Id =:= SessionId],
    {session, SessionId, false, http, _, _, _, keep_alive, Available} = Session,
    wait_keepalive_available(SessionId, Available, Deadline).

%% ----------------------------------------------------------------------------
%% gzip is not auto-decompressed.
%% ----------------------------------------------------------------------------

%% content-encoding: gzip -> the body is surfaced as the raw gzip bytes, the
%% content-encoding header preserved. httpc does NOT decompress.
t_gzip_not_decompressed(Base) ->
    {ok, {{"HTTP/1.1", 200, "OK"}, Headers, Body}} =
        httpc:request(get, {Base ++ "/gzip", []}, [], [{body_format, binary}]),
    "gzip" = proplists:get_value("content-encoding", Headers),
    %% gzip magic header 0x1f 0x8b; body equals zlib:gzip of the plaintext.
    <<16#1f, 16#8b, _/binary>> = Body,
    Body = zlib:gzip(<<"hello-gzipped">>),
    ok.

%% ----------------------------------------------------------------------------
%% get_options defaults.
%% ----------------------------------------------------------------------------

%% NB: cookies was switched to `enabled` at the top of run/0, so we read the
%% other two stable defaults here, plus assert cookies reflects our set.
t_get_options_defaults() ->
    {ok, Opts} = httpc:get_options([cookies, max_sessions, keep_alive_timeout]),
    enabled = proplists:get_value(cookies, Opts),
    2 = proplists:get_value(max_sessions, Opts),
    120000 = proplists:get_value(keep_alive_timeout, Opts),
    ok.

%% ----------------------------------------------------------------------------
%% Profiles.
%% ----------------------------------------------------------------------------

%% A named profile: start it, set a per-profile option, read it back, and drive
%% a request through it via httpc:request/5.
t_profile(Base) ->
    {ok, Pid} = inets:start(httpc, [{profile, deep_prof}]),
    true = is_pid(Pid),
    ok = httpc:set_options([{cookies, enabled}], deep_prof),
    {ok, [{cookies, enabled}]} = httpc:get_options([cookies], deep_prof),
    {ok, {{"HTTP/1.1", 200, "OK"}, _H, "hello"}} =
        httpc:request(get, {Base ++ "/plain", []}, [], [], deep_prof),
    ok.

%% ----------------------------------------------------------------------------
%% Controlled HTTP/1.1 responder.
%% ----------------------------------------------------------------------------

accept_loop(ListenSock) ->
    case gen_tcp:accept(ListenSock, 30000) of
        {ok, Sock} ->
            spawn(fun() -> serve(Sock, 0) end),
            accept_loop(ListenSock);
        {error, _} ->
            ok
    end.

%% serve/2 loops on a single connection: K is the per-connection request count,
%% used by the keep-alive route. A `connection: close` response ends the loop by
%% closing the socket; the client opens a fresh connection for the next request.
serve(Sock, K) ->
    ok = inet:setopts(Sock, [{active, false}]),
    case read_request(Sock, <<>>) of
        <<>> ->
            gen_tcp:close(Sock);
        Req ->
            [Line | _] = binary:split(Req, <<"\r\n">>),
            [Method, Target | _] = binary:split(Line, <<" ">>, [global]),
            {Response, KeepAlive} = route(Method, Target, Req, K),
            gen_tcp:send(Sock, Response),
            case KeepAlive of
                true -> serve(Sock, K + 1);
                false -> gen_tcp:close(Sock)
            end
    end.

read_request(Sock, Acc) ->
    case binary:match(Acc, <<"\r\n\r\n">>) of
        nomatch ->
            case gen_tcp:recv(Sock, 0, 30000) of
                {ok, Data} -> read_request(Sock, <<Acc/binary, Data/binary>>);
                {error, _} -> <<>>
            end;
        {_, _} ->
            Acc
    end.

%% route(Method, Target, Req, K) -> {iolist, KeepAlive::boolean()}.

%% Redirects (all close so framing is unambiguous).
route(_M, <<"/r303">>, _Req, _K) ->
    {redirect(303, "See Other", "/landed"), false};
route(_M, <<"/r307">>, _Req, _K) ->
    {redirect(307, "Temporary Redirect", "/landed"), false};
route(_M, <<"/r308">>, _Req, _K) ->
    {redirect(308, "Permanent Redirect", "/landed"), false};
route(_M, <<"/r301">>, _Req, _K) ->
    {redirect(301, "Moved Permanently", "/landed"), false};
route(_M, <<"/r302">>, _Req, _K) ->
    {redirect(302, "Found", "/landed"), false};
route(_M, <<"/r302p">>, _Req, _K) ->
    {redirect(302, "Found", "/landed"), false};
route(_M, <<"/loop">>, _Req, _K) ->
    {redirect(302, "Found", "/loop"), false};

%% Absolute Location built from the request's Host header so the client must
%% resolve a full scheme://host:port/path target.
route(_M, <<"/rabs">>, Req, _K) ->
    Host = host_header(Req),
    AbsLoc = "http://" ++ binary_to_list(Host) ++ "/landed",
    {redirect(302, "Found", AbsLoc), false};

%% Redirect landing: distinguish GET vs POST in the body.
route(<<"GET">>, <<"/landed">>, _Req, _K) ->
    {ok_body("text/plain", <<"landed-GET">>), false};
route(<<"POST">>, <<"/landed">>, _Req, _K) ->
    {ok_body("text/plain", <<"landed-POST">>), false};
route(<<"HEAD">>, <<"/landed">>, _Req, _K) ->
    %% HEAD landing: GET headers, no body.
    {[<<"HTTP/1.1 200 OK\r\n">>,
      <<"content-type: text/plain\r\n">>,
      <<"content-length: 10\r\n">>,
      <<"connection: close\r\n\r\n">>], false};

%% Cookies.
route(_M, <<"/cookie_set">>, _Req, _K) ->
    {[<<"HTTP/1.1 200 OK\r\n">>,
      <<"set-cookie: foo=bar; Path=/\r\n">>,
      <<"content-type: text/plain\r\n">>,
      <<"content-length: 2\r\n">>,
      <<"connection: close\r\n\r\n">>,
      <<"ok">>], false};
route(_M, <<"/cookie_check">>, Req, _K) ->
    Body = case has_cookie(Req) of true -> <<"yes">>; false -> <<"no">> end,
    {ok_body("text/plain", Body), false};

%% Streaming: chunked body delivered in two chunks "part1"/"part2".
route(_M, <<"/stream">>, _Req, _K) ->
    {[<<"HTTP/1.1 200 OK\r\n">>,
      <<"content-type: text/plain\r\n">>,
      <<"transfer-encoding: chunked\r\n">>,
      <<"connection: close\r\n\r\n">>,
      <<"5\r\npart1\r\n">>,
      <<"5\r\npart2\r\n">>,
      <<"0\r\n\r\n">>], false};

%% Keep-alive: omit `connection: close`, increment K so the body proves reuse.
route(_M, <<"/ka">>, _Req, K) ->
    Body = <<"resp-", (integer_to_binary(K))/binary>>,
    Len = integer_to_binary(byte_size(Body)),
    {[<<"HTTP/1.1 200 OK\r\n">>,
      <<"content-length: ", Len/binary, "\r\n\r\n">>,
      Body], true};

%% gzip: content-encoding gzip, raw gzip bytes.
route(_M, <<"/gzip">>, _Req, _K) ->
    Gz = zlib:gzip(<<"hello-gzipped">>),
    Len = integer_to_binary(byte_size(Gz)),
    {[<<"HTTP/1.1 200 OK\r\n">>,
      <<"content-type: text/plain\r\n">>,
      <<"content-encoding: gzip\r\n">>,
      <<"content-length: ", Len/binary, "\r\n">>,
      <<"connection: close\r\n\r\n">>,
      Gz], false};

%% Plain bodies for /hello and /plain.
route(_M, <<"/hello">>, _Req, _K) ->
    {ok_body("text/plain", <<"hello">>), false};
route(_M, <<"/plain">>, _Req, _K) ->
    {ok_body("text/plain", <<"hello">>), false};

route(_M, _T, _Req, _K) ->
    {[<<"HTTP/1.1 500 Internal Server Error\r\n">>,
      <<"content-length: 0\r\n">>,
      <<"connection: close\r\n\r\n">>], false}.

redirect(Code, Reason, Location) ->
    CodeB = integer_to_binary(Code),
    ReasonB = list_to_binary(Reason),
    LocB = list_to_binary(Location),
    [<<"HTTP/1.1 ", CodeB/binary, " ", ReasonB/binary, "\r\n">>,
     <<"location: ", LocB/binary, "\r\n">>,
     <<"content-length: 0\r\n">>,
     <<"connection: close\r\n\r\n">>].

ok_body(CType, Body) ->
    Len = integer_to_binary(byte_size(Body)),
    CTypeB = list_to_binary(CType),
    [<<"HTTP/1.1 200 OK\r\n">>,
     <<"content-type: ", CTypeB/binary, "\r\n">>,
     <<"content-length: ", Len/binary, "\r\n">>,
     <<"connection: close\r\n\r\n">>,
     Body].

has_cookie(Req) ->
    Lower = string:lowercase(Req),
    binary:match(Lower, <<"cookie: ">>) =/= nomatch
        andalso binary:match(Lower, <<"foo=bar">>) =/= nomatch.

%% Extract the Host header value (host:port) from a raw request, lowercased.
host_header(Req) ->
    Lines = binary:split(string:lowercase(Req), <<"\r\n">>, [global]),
    host_header_scan(Lines).

host_header_scan([]) ->
    <<"127.0.0.1">>;
host_header_scan([Line | Rest]) ->
    case Line of
        <<"host:", V/binary>> -> string:trim(V);
        _ -> host_header_scan(Rest)
    end.
