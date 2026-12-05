%% Parameterised maybe_improper_list lowering probe, compiled with the
%% `mise.toml`-pinned OTP (`erlc +debug_info`).
%%
%% `p/1` carries the terminator as the type parameter, so the nil
%% admission can only be decided after parameter substitution.
%% `q/0` carries the `{none()}` head control: a tuple whose only
%% component is `none()` has no values, so the whole list type is empty.
-module(improper_list_spec).

-type p(T) :: maybe_improper_list(atom(), T).
-type q() :: maybe_improper_list({none()}, done).
