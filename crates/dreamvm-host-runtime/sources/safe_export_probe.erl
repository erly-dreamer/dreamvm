%% `binary_to_term(Bin, [safe])` decodes an `EXPORT_EXT` only for an active
%% export entry (`dec_term`, `erts_active_export_entry`); unsafe decoding
%% creates the entry. OTP 29.0.5: `run/0` returns
%% `{badarg, true, true}`.
-module(safe_export_probe).
-export([run/0]).

run() ->
    Inactive = <<131, 113, 100, 0, 1, $m, 100, 0, 1, $f, 97, 1>>,
    Active = <<131, 113, 100, 0, 6, "erlang", 100, 0, 6, "length", 97, 1>>,
    Safe = try binary_to_term(Inactive, [safe]) of _ -> accepted
           catch error:badarg -> badarg end,
    {Safe,
     is_function(binary_to_term(Inactive), 1),
     binary_to_term(Active, [safe]) =:= fun erlang:length/1}.
