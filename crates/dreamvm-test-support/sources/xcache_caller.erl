%% Export-call-cache reload regression driver.
%%
%% `call_target/0` makes ONE cross-module `call_ext` into `xcache_target:val/0`.
%% Running it populates the per-callsite export cache in THIS module for the
%% `xcache_target:val/0` site. Re-running after a hot reload of `xcache_target`
%% must re-resolve (new code-load epoch + module-table snapshot), never serve
%% the stale v1 entry offset. See `dreamvm-core-code/tests/export_ic_epoch_and_trace_barrier.rs`.
-module(xcache_caller).
-export([call_target/0]).

call_target() -> xcache_target:val().
