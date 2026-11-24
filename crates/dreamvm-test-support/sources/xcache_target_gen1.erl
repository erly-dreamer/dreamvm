%% Generation 1 target for the export-call-cache reload regression
%% (see xcache_caller / dreamvm-core-code/tests/export_ic_epoch_and_trace_barrier.rs). The test
%% relabels this module to `xcache_target` (the name xcache_caller calls) before
%% registering it -- distinct source module names keep the fixture pipeline
%% one-source-per-beam while still driving a same-name hot reload. `val/0`
%% returns 1 and is the module's sole exported entry.
-module(xcache_target_gen1).
-export([val/0]).

val() -> 1.
