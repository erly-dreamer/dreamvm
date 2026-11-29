%% The same job lease with epoch fencing.
%%
%% `new/1`, `acquire/3`, `renew/3`, and `commits/1` are identical to
%% `job_lease_buggy`, so the two files can be read side by side. The fix is in
%% `commit/3`: a result is accepted only when it carries the epoch of the
%% current grant. A worker that kept working after its lease expired still
%% holds the old, lower epoch number, so its late commit is refused.
%%
%% The epoch works like a fencing token: storage that checks it stays correct
%% even when a worker cannot tell that it has lost its lease, for example
%% because its renewals were lost in a one-way network split.
-module(job_lease_fenced).
-export([new/1, acquire/3, renew/3, commit/3, commits/1]).

new(TtlMs) ->
    #{ttl => TtlMs, holder => none, epoch => 0, expires_at => 0, commits => []}.

acquire(Worker, Now, #{holder := Holder, expires_at := ExpiresAt} = Lease)
  when Holder =:= none; Now >= ExpiresAt ->
    #{epoch := Epoch, ttl := Ttl} = Lease,
    Next = Epoch + 1,
    {{granted, Next}, Lease#{holder := Worker, epoch := Next, expires_at := Now + Ttl}};
acquire(_Worker, _Now, #{holder := Holder} = Lease) ->
    {{busy, Holder}, Lease}.

renew(Worker, Now, #{holder := Worker, expires_at := ExpiresAt, ttl := Ttl} = Lease)
  when Now < ExpiresAt ->
    {ok, Lease#{expires_at := Now + Ttl}};
renew(_Worker, _Now, Lease) ->
    {lost, Lease}.

%% The fix: accept a result only from the current epoch.
commit(Worker, Epoch, #{epoch := Epoch, commits := Commits} = Lease) ->
    {ok, Lease#{commits := Commits ++ [{Worker, Epoch}]}};
commit(_Worker, Stale, #{epoch := Current} = Lease) ->
    {{error, {stale_epoch, Stale, Current}}, Lease}.

commits(#{commits := Commits}) ->
    Commits.
