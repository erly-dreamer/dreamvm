%% dreamvm_rolling_sentinel: v1 of the 2PC rolling-upgrade test sentinel.
%%
%% Used by the cluster rolling-upgrade acceptance smoke test
%% (Scenario 1, DREAM 2PC path) in
%% `crates/dreamvm-code-server-cluster/tests/rolling_upgrade_2pc.rs`.
%%
%% The test pre-loads THIS module on all nodes (v1), then executes a 2PC reload
%% with the v2 bytecode (`dreamvm_rolling_sentinel_v2.erl`, same module name).
%% Before commit: every node returns `v1` from `which/0`.
%% After commit:  every node returns `v2` from `which/0` atomically.
%%
%% Minimal surface: one export (`which/0`) so the test can observe the version
%% installed in the two-version registry without any OTP process plumbing.
-module(dreamvm_rolling_sentinel).
-export([which/0]).

which() -> v1.
