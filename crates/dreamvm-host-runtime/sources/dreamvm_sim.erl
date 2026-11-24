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

is_active() -> erlang:nif_error(undef).
node_names() -> erlang:nif_error(undef).
partition(_GroupA, _GroupB) -> erlang:nif_error(undef).
partition(_GroupA, _GroupB, _Opts) -> erlang:nif_error(undef).
heal_network() -> erlang:nif_error(undef).
reset_link(_NodeA, _NodeB) -> erlang:nif_error(undef).
set_link_delay(_NodeA, _NodeB, _DelayMs) -> erlang:nif_error(undef).
advance_time(_DeltaMs) -> erlang:nif_error(undef).
inject_fs_fault(_Node, _PathPrefix, _Fault) -> erlang:nif_error(undef).
check_fs_fault(_Path) -> erlang:nif_error(undef).
clear_fs_faults() -> erlang:nif_error(undef).
