%% Real ETF entries for fenced traversal, accounting and receiver-local identity.
-module(fenced_etf_encode).
-export([size/1, size/2, encode/1, encode/2, iovec/1, iovec/2,
         retained_self_message/1]).

size(Term) -> erlang:external_size(Term).
size(Term, Options) -> erlang:external_size(Term, Options).
encode(Term) -> term_to_binary(Term).
encode(Term, Options) -> term_to_binary(Term, Options).
iovec(Term) -> term_to_iovec(Term).
iovec(Term, Options) -> term_to_iovec(Term, Options).

%% Inspect the original value inside the receiver. process_info(messages)
%% copies its result and cannot establish the mailbox value's word identity.
retained_self_message(Term) ->
    self() ! Term,
    Encoded = term_to_binary(Term),
    receive
        Original -> {erts_debug:same(Term, Original), Encoded}
    end.
