//! Differential: selective receive and mailbox ordering, DREAM vs pinned OTP 29.
//!
//! One probe, compiled by the pinned `erlc` (so it carries the compiler's
//! receive-marker instructions), runs on both runtimes with one and with four
//! schedulers and every printed verdict must match:
//!
//! - a selective receive that skips 2000 foreign messages and leaves them in
//!   arrival order;
//! - the `gen:do_call` shape: a monitor reference, noise queued ahead of it, a
//!   reply that arrives last, and `demonitor(Ref, [flush])`;
//! - a receive started after an older reference's message is queued must not be
//!   skipped past it by the receive marker;
//! - signal ordering: a sender's messages precede its own link `EXIT` and
//!   monitor `DOWN`, over 200 rounds;
//! - per-sender FIFO with four concurrent senders;
//! - reply-alias semantics (a `reply` alias deactivates after one message) and
//!   `receive ... after 0` over a long queue;
//! - a sender's explicit `exit/2` ordered with its messages to a trapper,
//!   nested receives, `process_info(messages)` and timer
//!   message order;
//! - real `gen_server` calls over a long foreign queue, including a call that
//!   exits with the server.

mod support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_rx_probe).
-export([main/0, off_heap/0, init/1, handle_call/3, handle_cast/2]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

flush() ->
    receive M -> [M | flush()] after 0 -> [] end.

%% Selective receive that must skip a long run of foreign messages and leave
%% them in arrival order.
skip_foreign() ->
    Self = self(),
    [Self ! {foreign, N} || N <- lists:seq(1, 2000)],
    Self ! target,
    Got = receive target -> target end,
    Rest = flush(),
    {Got, length(Rest), lists:sublist(Rest, 3), lists:last(Rest),
     Rest =:= [{foreign, N} || N <- lists:seq(1, 2000)]}.

%% The gen:do_call shape: a monitor reference marks the receive, foreign
%% messages queue up in front of it, the reply arrives last.
do_call_shape() ->
    Parent = self(),
    {Server, Mref} = spawn_monitor(fun() ->
        receive {call, From, Tag} -> From ! {Tag, replied} end
    end),
    [Parent ! {noise, N} || N <- lists:seq(1, 500)],
    Tag = make_ref(),
    Server ! {call, Parent, Tag},
    Reply = receive
        {Tag, R} -> demonitor(Mref, [flush]), R;
        {'DOWN', Mref, process, _, Reason} -> {down, Reason}
    end,
    Rest = flush(),
    {Reply, length(Rest), Rest =:= [{noise, N} || N <- lists:seq(1, 500)]}.

%% A receive that starts after messages from an earlier reference are already
%% queued must not match them (receive marker must not skip older messages).
marker_not_skipping_old() ->
    Self = self(),
    Old = make_ref(),
    Self ! {Old, old},
    New = make_ref(),
    Self ! {New, new},
    First = receive {New, V} -> V end,
    Second = receive {Old, W} -> W end,
    {First, Second, flush()}.

%% Messages from one sender keep FIFO order with its own exit signal after them.
signals_after_messages(Rounds) ->
    Self = self(),
    process_flag(trap_exit, true),
    Results = [begin
        {Pid, Mref} = spawn_opt(fun() ->
            [Self ! {msg, I, N} || N <- lists:seq(1, 20)]
        end, [link, monitor]),
        Seen = collect(Pid, Mref, []),
        {I, Seen =:= expected(I)}
    end || I <- lists:seq(1, Rounds)],
    process_flag(trap_exit, false),
    [R || {_, false} = R <- Results].

expected(I) -> [{msg, I, N} || N <- lists:seq(1, 20)] ++ [exit, down].

collect(Pid, Mref, Acc) ->
    receive
        {msg, _, _} = M -> collect(Pid, Mref, [M | Acc]);
        {'EXIT', Pid, normal} -> collect2(Pid, Mref, [exit | Acc]);
        {'DOWN', Mref, process, Pid, normal} -> collect3(Pid, Mref, [down | Acc])
    end.

collect2(Pid, Mref, Acc) ->
    receive
        {'DOWN', Mref, process, Pid, normal} -> lists:reverse([down | Acc])
    end.

collect3(Pid, Mref, Acc) ->
    receive
        {'EXIT', Pid, normal} -> lists:reverse([exit | Acc])
    end.

%% Two senders: each sender's own messages stay ordered whatever the interleaving.
two_senders() ->
    Self = self(),
    [spawn(fun() -> [Self ! {S, N} || N <- lists:seq(1, 300)] end) || S <- [a, b, c, d]],
    All = [receive M -> M end || _ <- lists:seq(1, 1200)],
    [{S, [N || {S2, N} <- All, S2 =:= S] =:= lists:seq(1, 300)} || S <- [a, b, c, d]].

%% Alias replies and selective receive with timeouts.
alias_reply() ->
    Self = self(),
    Alias = alias([reply]),
    Server = spawn(fun() -> receive {req, A} -> A ! {A, ok}, A ! {A, again} end end),
    Server ! {req, Alias},
    First = receive {Alias, X} -> X after 1000 -> timeout end,
    Second = receive {Alias, Y} -> Y after 1000 -> timeout end,
    unalias(Alias),
    Self ! {Alias, late},
    Late = receive {Alias, Z} -> Z after 100 -> none end,
    {First, Second, Late, flush()}.

%% `receive ... after 0` over a long queue and a message that arrives later.
after_zero() ->
    Self = self(),
    [Self ! {junk, N} || N <- lists:seq(1, 1000)],
    Miss = receive wanted -> found after 0 -> missing end,
    spawn(fun() -> Self ! wanted end),
    Hit = receive wanted -> found after 2000 -> late end,
    {Miss, Hit, length(flush())}.

%% A sender's explicit exit signal is ordered with its messages to a trapper.
exit_signal_order() ->
    Self = self(),
    Child = spawn(fun() ->
        process_flag(trap_exit, true),
        Self ! ready,
        timer:sleep(50),
        Self ! {child_saw, flush_exit()}
    end),
    receive ready -> ok end,
    Child ! a,
    exit(Child, reason),
    Child ! b,
    receive {child_saw, Seen} -> Seen after 2000 -> timeout end.

flush_exit() ->
    receive
        {'EXIT', _, Reason} -> [{exit, Reason} | flush_exit()];
        M -> [M | flush_exit()]
    after 0 -> []
    end.

%% off_heap mailboxes keep the same selective-receive behaviour.
off_heap_queue() ->
    Old = process_flag(message_queue_data, off_heap),
    Self = self(),
    [Self ! {foreign, N} || N <- lists:seq(1, 1000)],
    Self ! target,
    Got = receive target -> target end,
    Rest = flush(),
    Mode = process_info(Self, message_queue_data),
    process_flag(message_queue_data, Old),
    {Got, length(Rest), Rest =:= [{foreign, N} || N <- lists:seq(1, 1000)], Mode}.

%% An inner receive inside an outer selective receive keeps both save positions.
nested_receive() ->
    Self = self(),
    Self ! {outer, 1},
    Self ! {inner, 1},
    Self ! {outer, 2},
    Self ! {inner, 2},
    R = receive
        {outer, 2} ->
            I = receive {inner, 2} -> got_inner_2 end,
            {outer_2, I, flush()}
    end,
    R.

%% process_info(messages) shows the queue in arrival order, with signals applied.
queue_inspection() ->
    Self = self(),
    [Self ! {m, N} || N <- lists:seq(1, 5)],
    {messages, Ms} = process_info(Self, messages),
    {message_queue_len, Len} = process_info(Self, message_queue_len),
    Taken = receive {m, 3} -> 3 end,
    {messages, After} = process_info(Self, messages),
    _ = flush(),
    {Ms =:= [{m, N} || N <- lists:seq(1, 5)], Len, Taken, After}.

%% Timers and messages: a timer message sent after an earlier one stays behind it.
timer_order() ->
    Self = self(),
    erlang:send_after(30, Self, {timer, 2}),
    Self ! {direct, 1},
    erlang:send_after(10, Self, {timer, 1}),
    [receive M -> M after 2000 -> timeout end || _ <- lists:seq(1, 3)].

off_heap() ->
    line("off_heap_queue", off_heap_queue()),
    halt(0).

init(State) -> {ok, State}.
handle_call({add, N}, _From, Acc) -> {reply, {ok, Acc + N}, Acc + N};
handle_call(get, _From, Acc) -> {reply, Acc, Acc}.
handle_cast(_, State) -> {noreply, State}.

%% Real gen_server calls (gen:do_call) with a long foreign queue in front of
%% each reply, including a call to a process that dies mid-call.
gen_server_calls() ->
    {ok, Pid} = gen_server:start_link(?MODULE, 0, []),
    Self = self(),
    [Self ! {noise, N} || N <- lists:seq(1, 300)],
    Replies = [gen_server:call(Pid, {add, N}) || N <- lists:seq(1, 50)],
    Final = gen_server:call(Pid, get),
    Noise = flush(),
    process_flag(trap_exit, true),
    Dead = try gen_server:call(Pid, bogus_request, 1000) catch exit:{{function_clause, _}, _} -> exit_function_clause end,
    Exit = receive {'EXIT', Pid, _} -> exit_signal after 1000 -> no_exit end,
    process_flag(trap_exit, false),
    {lists:last(Replies), Final, length(Noise), Noise =:= [{noise, N} || N <- lists:seq(1, 300)], Dead, Exit}.

main() ->
    line("skip_foreign", skip_foreign()),
    line("do_call_shape", do_call_shape()),
    line("marker_not_skipping_old", marker_not_skipping_old()),
    line("signals_after_messages", signals_after_messages(200)),
    line("two_senders", two_senders()),
    line("alias_reply", alias_reply()),
    line("after_zero", after_zero()),
    line("exit_signal_order", exit_signal_order()),
    line("nested_receive", nested_receive()),
    line("queue_inspection", queue_inspection()),
    line("timer_order", timer_order()),
    line("gen_server_calls", gen_server_calls()),
    halt(0).
"#;

fn compare(label: &str, schedulers: &str) {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("receive-mailbox-order");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_rx_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        label,
        &otp_root,
        &code_dir,
        &["+S", schedulers],
        "dream_rx_probe:main().",
        &[],
        12,
    );
}

/// KNOWN-RED: `process_flag(message_queue_data, off_heap)` is not recorded (the
/// next call still reports `on_heap`) and `process_info(Pid, message_queue_data)`
/// raises `badarg`. Owner: process flag and `process_info` handling in
/// `dreamvm-core-exec`.
#[test]
#[ignore = "KNOWN-RED: message_queue_data off_heap is not recorded and process_info(message_queue_data) raises badarg"]
fn off_heap_mailbox_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("receive-off-heap");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_rx_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "off_heap mailbox",
        &otp_root,
        &code_dir,
        &[],
        "dream_rx_probe:off_heap().",
        &[],
        1,
    );
}

#[test]
fn receive_and_mailbox_order_match_pinned_otp_on_one_scheduler() {
    compare("receive/mailbox order, +S 1:1", "1:1");
}

#[test]
fn receive_and_mailbox_order_match_pinned_otp_on_four_schedulers() {
    compare("receive/mailbox order, +S 4:4", "4:4");
}
