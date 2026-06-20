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
-export([hello/3, with_input/3, set_status/3, crash/3, dump_env/3, post_input/3]).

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

%% Dump the STABLE subset of the ESI Env proplist mod_esi builds from the
%% `#mod{}` record (httpd_script_env:create_env/3). This proves DREAM populates
%% the script-environment contract identically to C BEAM. Volatile keys
%% (host_name/resolve, server_port, connect_addr, peer_cert) are excluded so the
%% diff stays deterministic across VMs; the keys kept below are functions of the
%% request line + config only, hence byte-identical on both.
dump_env(SessionID, Env, Input) ->
    mod_esi:deliver(SessionID, "Content-Type: text/plain\r\n\r\n"),
    Stable = [
        server_software, gateway_interface, server_protocol,
        request_method, remote_addr, query_string, script_name,
        http_host, http_connection, http_other
    ],
    Lines = [
        io_lib:format("~p=~p~n", [K, proplists:get_value(K, Env, '<missing>')])
     || K <- Stable
    ],
    mod_esi:deliver(SessionID, ["INPUT=", Input, "\n", Lines]).

%% Echo the request entity body back. For a POST, mod_esi populates Input from
%% the request body (httpd_script_env:create_script_elements/3, entity_body),
%% not the query string -- a distinct plumbing path from with_input/3.
post_input(SessionID, _Env, Input) ->
    mod_esi:deliver(SessionID, "Content-Type: text/plain\r\n\r\n"),
    mod_esi:deliver(SessionID, ["POSTINPUT=", Input]).
