-module(dreamvm_sim).
-moduledoc "Deterministic cluster simulation: time control, network faults, and filesystem faults.".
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

-doc "Returns `true` when running inside deterministic simulation mode.".
-spec is_active() -> boolean().
is_active() -> erlang:nif_error(undef).

-doc "Lists simulated cluster node names.".
-spec node_names() -> [node()] | {error, not_in_simulation}.
node_names() -> erlang:nif_error(undef).

-doc "Partitions links between `GroupA` and `GroupB`.".
-spec partition([node()] | node(), [node()] | node()) -> ok | {error, term()}.
partition(_GroupA, _GroupB) -> erlang:nif_error(undef).

-doc "Partitions links between `GroupA` and `GroupB` with options.".
-spec partition([node()] | node(), [node()] | node(), map() | atom()) -> ok | {error, term()}.
partition(_GroupA, _GroupB, _Opts) -> erlang:nif_error(undef).

-doc "Heals all simulated network partitions.".
-spec heal_network() -> ok | {error, not_in_simulation}.
heal_network() -> erlang:nif_error(undef).

-doc "Resets link state between `NodeA` and `NodeB`.".
-spec reset_link(node(), node()) -> ok | {error, term()}.
reset_link(_NodeA, _NodeB) -> erlang:nif_error(undef).

-doc "Sets synthetic one-way latency between `NodeA` and `NodeB`.".
-spec set_link_delay(node(), node(), non_neg_integer()) -> ok | {error, term()}.
set_link_delay(_NodeA, _NodeB, _DelayMs) -> erlang:nif_error(undef).

-doc "Advances simulated clock by `DeltaMs` milliseconds.".
-spec advance_time(non_neg_integer()) -> ok | {error, term()}.
advance_time(_DeltaMs) -> erlang:nif_error(undef).

-doc "Injects a simulated filesystem fault on `Node` for paths under `PathPrefix`.".
-spec inject_fs_fault(node(), binary() | string(), atom()) -> ok | {error, term()}.
inject_fs_fault(_Node, _PathPrefix, _Fault) -> erlang:nif_error(undef).

-doc "Checks the simulated filesystem fault state for `Path`.".
-spec check_fs_fault(binary() | string()) -> ok | {error, atom()}.
check_fs_fault(_Path) -> erlang:nif_error(undef).

-doc "Clears all injected simulated filesystem faults.".
-spec clear_fs_faults() -> ok | {error, not_in_simulation}.
clear_fs_faults() -> erlang:nif_error(undef).
