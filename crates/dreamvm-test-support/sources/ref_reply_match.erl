-module(ref_reply_match).
-export([probe_plain/0, probe_alias_tag/0, probe_mismatch/0, echo_server/0]).

%% Reference reply-match fidelity under cross-process copy (serving-flip HOP 10).
%%
%% The serving core-scale flip has been blocked for nine hops by a ~1/36k
%% gen_server:call reply orphan under `+S N` work-stealing. Hops 1-9 proved the
%% reply is DELIVERED, correctly ROUTED, SCANNABLE, and the WAKEUP fires -- yet
%% the parked `receive {[alias|Mref], Reply} -> ...` never consumes it; it
%% surfaces late in gen's handle_info catch-all. The ONE mechanism none of the
%% nine hops tested: does the delivered `[alias|Ref]` tag term-EQUAL the parked
%% receive pattern's `Ref` after the ref has travelled through the live copy
%% path (copy_into / detach on every cross-process send + a migration re-home)?
%%
%% A gen_server:call ref makes a round trip: the caller mints it, sends it in
%% the request (one cross-process copy into the server's mailbox), the server
%% replies with the same ref in the reply tag (a second cross-process copy back
%% into the caller's mailbox). Each hop runs `copy_into` (a deep clone of the
%% boxed ref). If the ref's internal representation diverged across ANY copy --
%% a re-stamped creation, a re-packed id array, a normalised-vs-expanded repr --
%% the `=:=` match in the caller's `receive` would fail and the reply would be
%% orphaned to the `after` clause. This fixture drives that exact round trip
%% through the real interp and asserts the `=:=` match holds.
%%
%% OTP semantics: a reference is globally unique; `=:=` on references is
%% representation-independent (compares node + id words, creation-insensitive
%% for local refs); a copied reference term-equals its original regardless of
%% how many times it has been copied between process heaps.

%% echo_server: receive {From, Tag, Payload}, reply {Tag, Payload} back.
%% `Tag` is whatever the caller sent (a bare ref, or an `[alias|Ref]` cons) --
%% it is copied into this server's heap on receipt and copied back out on reply.
echo_server() ->
    receive
        {From, Tag, Payload} ->
            From ! {Tag, Payload}
    end.

%% probe_plain: a bare-ref reply tag round-trips and `=:=`-matches.
%% Caller mints Ref, sends {self(), Ref, ok}; server replies {Ref, ok}; the
%% caller's selective receive matches on the bound Ref (a copy that made the
%% same round trip via the request it never sent -- here the pattern Ref is the
%% caller's original, the delivered Ref is the twice-copied one).
probe_plain() ->
    Ref = make_ref(),
    S = spawn(ref_reply_match, echo_server, []),
    S ! {self(), Ref, ok},
    receive
        {Ref, R} -> R
    after 2000 ->
        %% The twice-copied delivered Ref did not `=:=` the pattern Ref: the
        %% ref representation diverged under copy. This is the RED symptom.
        orphaned
    end.

%% probe_alias_tag: the EXACT live gen:call reply-tag shape `[alias|Ref]`.
%% The reply tag is a cons cell with head `alias` and tail the ref. The caller's
%% receive pattern `{[alias|Ref], R}` compares the delivered cons's tail ref
%% against the bound Ref via `=:=`. This isolates the HOP-10 hypothesis for the
%% real reply-tag term shape, not just a bare ref.
probe_alias_tag() ->
    Ref = make_ref(),
    S = spawn(ref_reply_match, echo_server, []),
    S ! {self(), [alias | Ref], done},
    receive
        {[alias | Ref], R} -> R
    after 2000 ->
        orphaned
    end.

%% probe_mismatch: the negative control / teeth check. The caller mints TWO
%% distinct references, sends the reply tagged with the first, and parks in a
%% `receive` matching on the SECOND. Two distinct references never `=:=`, so the
%% receive MUST NOT match and the `after` clause MUST fire -- returning
%% `orphaned`. This proves the `=:=` reference comparison genuinely gates the
%% match (the receive is not matching on shape alone), so a GREEN on the real
%% probes above means the copied reference truly term-equalled the original --
%% the assertion is not vacuous.
probe_mismatch() ->
    Ref = make_ref(),
    Other = make_ref(),
    S = spawn(ref_reply_match, echo_server, []),
    S ! {self(), Ref, ok},
    receive
        {Other, R} -> R
    after 500 ->
        orphaned
    end.
