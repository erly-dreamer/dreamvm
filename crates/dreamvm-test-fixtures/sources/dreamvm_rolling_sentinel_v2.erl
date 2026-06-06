%% dreamvm_rolling_sentinel (v2): the upgrade target for the 2PC rolling-upgrade test.
%%
%% Same module name as `dreamvm_rolling_sentinel.erl` (v1) but stored in a
%% differently named source file so both v1 and v2 can coexist in the test
%% fixture directory. The compiled `.beam` has module name
%% `dreamvm_rolling_sentinel` -- the same as v1 -- so the 2PC coordinator can
%% submit it as a "new version of dreamvm_rolling_sentinel".
%%
%% Used by `crates/dreamvm-code-server-cluster/tests/rolling_upgrade_2pc.rs`.
%% After a successful 2PC commit, every node's `which/0` returns `v2`.
-module(dreamvm_rolling_sentinel).
-export([which/0]).

which() -> v2.
