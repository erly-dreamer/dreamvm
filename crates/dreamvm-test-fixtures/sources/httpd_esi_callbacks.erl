%% ESI callback module for the httpd mod_esi differential probe.
%%
%% These are the dynamic Erlang handlers that `mod_esi` dispatches to for a
%% `GET /cgi-bin/erl/httpd_esi_callbacks:Func` request. The "new" streaming ESI
%% API is used: the handler receives `(SessionID, Env, Input)` and streams its
%% response back via `mod_esi:deliver/2`. The FIRST deliver carries the HTTP
%% headers (terminated by a blank line); subsequent delivers are the body.
%%
%% OTP source authority: ~/github/erlang/otp/lib/inets/src/http_server/mod_esi.erl
%% (OTP 29.0.1 / inets-9.7): erl_scheme_webpage_chunk/5 + deliver/2 +
%% httpd_esi:handle_headers/1 (default 200, "status: NNN ..." overrides).
-module(httpd_esi_callbacks).
-export([hello/3, with_input/3, set_status/3, crash/3]).

%% Plain 200: emit a Content-Type header then a fixed body. handle_headers/1
%% defaults the status to 200 when no "status:" pseudo-header is present.
hello(SessionID, _Env, _Input) ->
    mod_esi:deliver(SessionID, "Content-Type: text/html\r\n\r\n"),
    mod_esi:deliver(SessionID, "<html><body>esi hello</body></html>").

%% Echo the query string back so the diff exercises Input plumbing
%% (mod_esi:erl/3 splits the URI on `?` or `/` to populate Input).
with_input(SessionID, _Env, Input) ->
    mod_esi:deliver(SessionID, "Content-Type: text/plain\r\n\r\n"),
    mod_esi:deliver(SessionID, ["input=", Input]).

%% Drive a non-200 status through the "status:" pseudo-header that
%% httpd_esi:handle_headers/1 parses into the real HTTP status code.
set_status(SessionID, _Env, _Input) ->
    mod_esi:deliver(SessionID,
        "status: 201 Created\r\nContent-Type: text/plain\r\n\r\n"),
    mod_esi:deliver(SessionID, "created").

%% Crash inside the handler -> mod_esi exits {mod_esi_linked_process_died, ...}
%% -> httpd_response renders a 500 Internal Server Error page.
crash(_SessionID, _Env, _Input) ->
    erlang:error(deliberate_esi_crash).
