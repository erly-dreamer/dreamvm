%% Unknown-application get_env result shapes through the real call_ext path.
%%
%% OTP serves these through application_controller's ac_tab. DREAM's bare
%% scheduler has no ac_tab, so its intercept must return the same public values
%% without manufacturing legacy terms under the selected heap authority.
-module(application_get_env_probe).

-export([run/0]).

run() ->
    {application_controller:get_env(dreamvm_unknown_app, missing_key),
     application_controller:get_env(dreamvm_unknown_app, missing_key, fallback)}.
