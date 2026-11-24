%% EEP-76 priority messages (OTP 28+): differential fixture.
%%
%% A priority message is one sent with `erlang:send(Alias, Msg, [priority])`
%% where `Alias` is an *active priority alias* created by
%% `erlang:alias([priority])`. Priority messages are placed AHEAD of ordinary
%% messages in the receiver's mailbox, FIFO within the priority class and FIFO
%% within the ordinary class. Both the priority alias AND the `[priority]`
%% option are required; missing either yields an ordinary message.
%%
%% Every function returns the mailbox drain order as a list, so DREAM's result
%% can be byte-compared against OTP 29.0.5 (verified live).
-module(eep76_priority_msg_test).
-export([interleave/0, inner_before_priority/0, unalias_before_receive/0, plain_alias/0, no_option/0, across/0]).

%% Drain the whole mailbox in receive (mailbox) order.
collect(Acc) ->
    receive
        X -> collect([X | Acc])
    after 0 ->
        reverse(Acc, [])
    end.

reverse([], Acc) -> Acc;
reverse([H | T], Acc) -> reverse(T, [H | Acc]).

%% Single process: interleave 3 priority + 3 ordinary self-sends, then drain.
%% OTP 29.0.5: [p1,p2,p3,n1,n2,n3] -- priority first (FIFO), then ordinary (FIFO).
interleave() ->
    Self = self(),
    Alias = alias([priority]),
    Self ! n1,
    erlang:send(Alias, p1, [priority]),
    Self ! n2,
    erlang:send(Alias, p2, [priority]),
    Self ! n3,
    erlang:send(Alias, p3, [priority]),
    collect([]).

%% OTP-29.0.5: an explicit self observation moves n1 into inner. A later
%% priority alias signal stays outer until the original inner queue is spent.
inner_before_priority() ->
    Self = self(),
    Self ! n1,
    {messages, [n1]} = process_info(Self, messages),
    Alias = alias([priority]),
    erlang:send(Alias, p, [priority]),
    collect([]).

%% OTP-29.0.5: alias liveness is checked when the target folds the signal.
%% A successful self send does not eagerly accept the priority message.
unalias_before_receive() ->
    Alias = alias([priority]),
    erlang:send(Alias, p, [priority]),
    true = unalias(Alias),
    collect([]).

%% Ordinary alias (no [priority] on the alias) + [priority] send option.
%% The message is NOT a priority message -> ordinary tail order.
%% OTP 29.0.5: [n1,p1,n2,p2].
plain_alias() ->
    Self = self(),
    Alias = alias([]),
    Self ! n1,
    erlang:send(Alias, p1, [priority]),
    Self ! n2,
    erlang:send(Alias, p2, [priority]),
    collect([]).

%% Priority alias but sent WITHOUT the [priority] option (the `!` operator).
%% The message is NOT a priority message -> ordinary tail order.
%% OTP 29.0.5: [n1,p1,n2,p2].
no_option() ->
    Self = self(),
    Alias = alias([priority]),
    Self ! n1,
    Alias ! p1,
    Self ! n2,
    Alias ! p2,
    collect([]).

%% Cross-process: the receiver owns the priority alias, the sender interleaves,
%% and the receiver is parked in a selective `receive go` while the priority
%% messages are inserted ahead of the ordinary ones.
%% OTP 29.0.5: [p1,p2,p3,n1,n2,n3].
across() ->
    Parent = self(),
    spawn(fun() ->
        Alias = alias([priority]),
        Parent ! {ready, Alias, self()},
        receive go -> ok end,
        Parent ! {order, collect([])}
    end),
    receive
        {ready, Alias, RPid} ->
            RPid ! n1,
            erlang:send(Alias, p1, [priority]),
            RPid ! n2,
            erlang:send(Alias, p2, [priority]),
            RPid ! n3,
            erlang:send(Alias, p3, [priority]),
            RPid ! go
    end,
    receive
        {order, Order} -> Order
    end.
