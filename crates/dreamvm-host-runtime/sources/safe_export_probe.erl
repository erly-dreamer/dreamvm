%% `binary_to_term(Bin, [safe])` decodes an `EXPORT_EXT` only while the VM
%% holds an active export entry for its module, function, and arity
%% (`dec_term`, `erts_active_export_entry`); the names being interned as
%% atoms is not enough, and unsafe decoding creates the entry. Pinned
%% OTP 29.1.2 and DREAM: `run/0` returns `{badarg, {m, f}, 1, true}`.
-module(safe_export_probe).
-export([run/0]).

run() ->
    Inactive = <<131, 113, 100, 0, 1, $m, 100, 0, 1, $f, 97, 1>>,
    Active = <<131, 113, 100, 0, 6, "erlang", 100, 0, 6, "length", 97, 1>>,
    %% Intern both encoded names at run time before the safe decode, so its
    %% badarg isolates the active-export check from atom admission. Unsafe
    %% `binary_to_term/1` is not a pure BIF, so the compiler cannot fold
    %% these calls away the way it folds `binary_to_atom/2` on a literal
    %% binary (the OTP 29 compiler evaluates any pure BIF whose arguments
    %% are all literals, `sys_core_fold:fold_call_1`).
    Admitted = {binary_to_term(<<131, 100, 0, 1, $m>>),
                binary_to_term(<<131, 100, 0, 1, $f>>)},
    Safe = try binary_to_term(Inactive, [safe]) of _ -> accepted
           catch error:badarg -> badarg end,
    Ordinary = binary_to_term(Inactive),
    {module, M} = erlang:fun_info(Ordinary, module),
    {name, F} = erlang:fun_info(Ordinary, name),
    {arity, A} = erlang:fun_info(Ordinary, arity),
    {Safe, Admitted = {M, F}, A, binary_to_term(Active, [safe]) =:= fun erlang:length/1}.
