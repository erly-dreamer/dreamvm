%% A job lease with the classic stale-holder bug.
%%
%% A coordinator hands out a time-limited lease on one job (writing the daily
%% billing report). Whoever holds the lease does the work and commits the
%% result. The holder keeps the lease alive by renewing it; if renewals stop
%% arriving, the lease expires and another worker may take it.
%%
%% Each grant carries an epoch number that goes up by one per grant. This
%% module records the epoch but never checks it when a result is committed,
%% so a worker that lost its lease without noticing can still commit. That is
%% the bug `job_lease_fenced` fixes.
%%
%% Every function is pure: it takes the lease and the current time in
%% milliseconds and returns `{Reply, NewLease}`. The caller owns the clock.
-module(job_lease_buggy).
-export([new/1, acquire/3, renew/3, commit/3, commits/1]).

%% A free lease that lasts `TtlMs` after each grant or renewal.
new(TtlMs) ->
    #{ttl => TtlMs, holder => none, epoch => 0, expires_at => 0, commits => []}.

%% Grant the lease when it is free or has expired; otherwise name the holder.
acquire(Worker, Now, #{holder := Holder, expires_at := ExpiresAt} = Lease)
  when Holder =:= none; Now >= ExpiresAt ->
    #{epoch := Epoch, ttl := Ttl} = Lease,
    Next = Epoch + 1,
    {{granted, Next}, Lease#{holder := Worker, epoch := Next, expires_at := Now + Ttl}};
acquire(_Worker, _Now, #{holder := Holder} = Lease) ->
    {{busy, Holder}, Lease}.

%% The current holder extends its lease; anyone else learns it is gone.
renew(Worker, Now, #{holder := Worker, expires_at := ExpiresAt, ttl := Ttl} = Lease)
  when Now < ExpiresAt ->
    {ok, Lease#{expires_at := Now + Ttl}};
renew(_Worker, _Now, Lease) ->
    {lost, Lease}.

%% The bug: any worker's result is accepted, whatever epoch it was granted.
commit(Worker, Epoch, #{commits := Commits} = Lease) ->
    {ok, Lease#{commits := Commits ++ [{Worker, Epoch}]}}.

%% Every accepted result as `{Worker, Epoch}`, oldest first.
commits(#{commits := Commits}) ->
    Commits.
