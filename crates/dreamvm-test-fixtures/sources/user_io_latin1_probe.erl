-module(user_io_latin1_probe).
-export([run/3, invalid_utf8/1, unicode_control/2]).

%% Send actual io_request messages to DREAM's registered user process. The
%% caller waits for every reply, so output work cannot be optimized away or
%% left pending when the fixture exits.
run(Mode, Count, Chars) when is_integer(Count), Count >= 0 ->
    run_requests(Mode, Count, Chars).

run_requests(_Mode, 0, _Chars) ->
    ok;
run_requests(Mode, Count, Chars) ->
    ok = request(Mode, Chars),
    run_requests(Mode, Count - 1, Chars).

request(direct, Chars) ->
    io_request({put_chars, unicode, Chars});
request(formatted, Chars) ->
    io_request({put_chars, unicode, io_lib, format, ["~ts", [Chars]]}).

invalid_utf8(Chars) ->
    {error, {put_chars, unicode, Chars}} =
        io_request({put_chars, unicode, Chars}),
    ok.

unicode_control(Count, Chars) ->
    ok = io_request({setopts, [{encoding, unicode}]}),
    run_requests(direct, Count, Chars).

io_request(Request) ->
    Ref = make_ref(),
    user ! {io_request, self(), Ref, Request},
    receive
        {io_reply, Ref, Reply} -> Reply
    after 5000 ->
        timeout
    end.
