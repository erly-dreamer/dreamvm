%% BEAM steps a fiber-home Rust process asks its scheduler to run in its own
%% process, so they act on that process as OTP code would. The module's other
%% functions, `start_native_child/4` and `halt_vm/1`, are native BIFs that
%% `native_children` registers.
-module('__dreamvm_host').
-export([set_trap_exit/1, raise_exit/1]).

%% `process_flag(trap_exit, Enabled)` for the calling process.
set_trap_exit(Enabled) ->
    process_flag(trap_exit, Enabled).

%% Exits the calling process with `Reason`.
raise_exit(Reason) ->
    exit(Reason).
