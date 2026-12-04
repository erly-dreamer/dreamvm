-module(nested_receive_saveptr).
-export([probe/0, probe_multi/0, server/1, server_multi/1]).

%% Nested selective-receive save-pointer probe (serving-flip HOP 9).
%%
%% The gen:call orphan shape: a process handles an OUTER receive by making a
%% NESTED gen:call, parking in an INNER selective receive. A message that
%% matches the OUTER pattern but arrives (and is skipped) DURING the inner
%% receive must be matched by the OUTER receive when it resumes -- never
%% orphaned to a later receive.
%%
%% OTP semantics (erl_message.c): the per-process save pointer is SINGLE and
%% shared by every nested receive. `remove_message` (a match) and `timeout`
%% (an after clause) both `erts_msgq_set_save_first` -- reset it to the head.
%% So the inner receive, on matching its own message, resets the save pointer;
%% the outer resume then re-scans the whole queue from the head and finds the
%% message the inner scan skipped. The skipped message is never lost.

%% server: OUTER receive; the matched clause body runs an INNER selective
%% receive. `outer_resume/1` is the resumed OUTER receive.
server(Driver) ->
    receive
        outer_start ->
            Driver ! {self(), inner_ready},
            %% INNER selective receive: matches only {inner, _}.
            receive
                {inner, IVal} ->
                    Driver ! {self(), {inner_matched, IVal}},
                    outer_resume(Driver)
            end
    end.

outer_resume(Driver) ->
    receive
        {outer_late, LVal} ->
            Driver ! {self(), {outer_matched, LVal}}
    end.

probe() ->
    Driver = self(),
    S = spawn(nested_receive_saveptr, server, [Driver]),
    %% Kick off: the outer receive matches `outer_start`, consumes it (save
    %% pointer reset to head), and enters the inner receive.
    S ! outer_start,
    receive {S, inner_ready} -> ok end,
    %% `outer_start` is consumed and the mailbox is empty. Send the
    %% OUTER-matching late message FIRST, then the INNER message. FIFO from
    %% this single driver puts {outer_late, _} AHEAD of {inner, _} in S's
    %% mailbox, so the inner scan skips {outer_late, _} (advancing the save
    %% pointer past it) and matches {inner, _}. On a correct save-pointer
    %% reset the outer resume then finds the skipped {outer_late, _}.
    S ! {outer_late, late_payload},
    S ! {inner, inner_payload},
    receive {S, {inner_matched, _}} -> ok end,
    receive
        {S, {outer_matched, V}} -> V
    after 2000 ->
        %% The outer resume never matched the skipped message: a stale
        %% save pointer orphaned it. This is the RED symptom.
        orphaned
    end.

%% probe_multi: two OUTER-matching messages plus non-matching noise skipped by
%% the inner receive, exercising `advance_save` over several entries and
%% asserting the resumed OUTER receives match the skipped messages in
%% mailbox order (a before b) with the noise left untouched.
server_multi(Driver) ->
    receive
        outer_start ->
            Driver ! {self(), inner_ready},
            receive
                {inner, IVal} ->
                    Driver ! {self(), {inner_matched, IVal}},
                    outer_resume_multi(Driver, [])
            end
    end.

outer_resume_multi(Driver, Acc) ->
    receive
        {outer_late, V} ->
            case Acc of
                [] ->
                    outer_resume_multi(Driver, [V]);
                _ ->
                    %% Conservation: the noise entries the inner scan skipped
                    %% must still be queued, in send order, when the outer
                    %% resume finishes. Drain and assert both before reporting.
                    [noise_one, noise_two] = queued_noise(),
                    Driver ! {self(), {outer_order, lists:reverse([V | Acc])}}
            end
    end.

queued_noise() ->
    receive
        noise_one = Noise -> [Noise | queued_noise()];
        noise_two = Noise -> [Noise | queued_noise()]
    after 0 -> []
    end.

probe_multi() ->
    Driver = self(),
    S = spawn(nested_receive_saveptr, server_multi, [Driver]),
    S ! outer_start,
    receive {S, inner_ready} -> ok end,
    %% Interleave outer-matching messages with non-matching noise, all landing
    %% AHEAD of the inner match. The inner scan skips every one of them (the noise
    %% AND the outer_late tuples), advancing the save pointer, then matches
    %% {inner, _}. The two outer_late messages must survive in order.
    S ! {outer_late, a},
    S ! noise_one,
    S ! {outer_late, b},
    S ! noise_two,
    S ! {inner, done},
    receive {S, {inner_matched, _}} -> ok end,
    receive
        {S, {outer_order, Order}} -> Order
    after 2000 ->
        orphaned
    end.
