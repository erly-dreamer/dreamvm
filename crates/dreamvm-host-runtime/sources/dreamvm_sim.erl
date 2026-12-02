%% Companion stub module for `dreamvm_sim` deterministic simulation kernel BIFs.
-module(dreamvm_sim).
-export([
    is_active/0,
    node_names/0,
    partition/2,
    partition/3,
    heal_network/0,
    reset_link/2,
    set_link_delay/3,
    advance_time/1,
    inject_fs_fault/3,
    check_fs_fault/1,
    clear_fs_faults/0
]).

-spec is_active() -> boolean().
is_active() -> erlang:nif_error(undef).

-spec node_names() -> [node()] | {error, not_in_simulation}.
node_names() -> erlang:nif_error(undef).

-spec partition([node()] | node(), [node()] | node()) -> ok | {error, term()}.
partition(_GroupA, _GroupB) -> erlang:nif_error(undef).

-spec partition([node()] | node(), [node()] | node(), map() | atom()) -> ok | {error, term()}.
partition(_GroupA, _GroupB, _Opts) -> erlang:nif_error(undef).

-spec heal_network() -> ok | {error, not_in_simulation}.
heal_network() -> erlang:nif_error(undef).

-spec reset_link(node(), node()) -> ok | {error, term()}.
reset_link(_NodeA, _NodeB) -> erlang:nif_error(undef).

-spec set_link_delay(node(), node(), non_neg_integer()) -> ok | {error, term()}.
set_link_delay(_NodeA, _NodeB, _DelayMs) -> erlang:nif_error(undef).

-spec advance_time(non_neg_integer()) -> ok | {error, term()}.
advance_time(_DeltaMs) -> erlang:nif_error(undef).

-spec inject_fs_fault(term(), term(), term()) -> ok | {error, term()}.
inject_fs_fault(_Node, _PathPrefix, _Fault) -> erlang:nif_error(undef).

-spec check_fs_fault(term()) -> ok | {error, atom()}.
check_fs_fault(_Path) -> erlang:nif_error(undef).

-spec clear_fs_faults() -> ok | {error, not_in_simulation}.
clear_fs_faults() -> erlang:nif_error(undef).
