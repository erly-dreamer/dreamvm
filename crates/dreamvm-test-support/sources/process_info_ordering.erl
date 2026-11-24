%% `process_info/1,2` on another process is a signal-ordered request.
%%
%% OTP's authority: `process_info_aux` / `erts_proc_sig_send_process_info_request`
%% (erts/emulator/beam/erl_bif_info.c, erl_proc_sig_queue.c). The target answers
%% from its own state after every signal the caller sent it earlier, so a
%% resume, a message, or a link the caller just sent is already visible.
%% Output is pid-free and printed by the program itself.
-module(process_info_ordering).
-export([run/0]).

run() ->
    io:format("~0p~n", [[{after_resume, after_resume()},
                          {messages, messages()},
                          {links, links()},
                          {dictionary, dictionary()},
                          {seq_token, seq_token()},
                          {dead, dead()},
                          {bad_items, bad_items()}]]).

idle() ->
    receive stop -> ok end.

%% A resume sent before the request is handled before it.
after_resume() ->
    P = spawn(fun idle/0),
    true = erlang:suspend_process(P),
    Held = process_info(P, status),
    true = erlang:resume_process(P),
    {status, After} = process_info(P, status),
    P ! stop,
    {Held, After =/= suspended}.

messages() ->
    P = spawn(fun idle/0),
    P ! one,
    P ! two,
    R = {process_info(P, messages), process_info(P, message_queue_len)},
    P ! stop,
    R.

links() ->
    P = spawn(fun idle/0),
    true = link(P),
    {links, Links} = process_info(P, links),
    true = unlink(P),
    {links, After} = process_info(P, links),
    P ! stop,
    {Links =:= [self()], After}.

dictionary() ->
    Parent = self(),
    P = spawn(fun() -> put(key, value), Parent ! ready, idle() end),
    receive ready -> ok end,
    R = {process_info(P, dictionary), process_info(P, {dictionary, key}),
         process_info(P, [registered_name, trap_exit])},
    P ! stop,
    R.

seq_token() ->
    Parent = self(),
    P = spawn(fun() -> seq_trace:set_token(label, worker), Parent ! ready, idle() end),
    receive ready -> ok end,
    {sequential_trace_token, Token} = process_info(P, sequential_trace_token),
    P ! stop,
    element(2, Token).

dead() ->
    {P, M} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', M, process, P, _} -> ok end,
    {process_info(P, status), process_info(P), process_info(P, [status])}.

bad_items() ->
    P = spawn(fun idle/0),
    R = [try process_info(P, I) catch C:E -> {C, E} end
         || I <- [no_such_item, [status, no_such_item], "status", {dictionary}]],
    P ! stop,
    R.
