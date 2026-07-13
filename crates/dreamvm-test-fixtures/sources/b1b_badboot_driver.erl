%% Regression driver for an application whose start/2 fails, asserting
%% application:start yields {error, _} rather than faulting the booting process.
%%
%% This pins the application-master failure contract: a bad callback return is
%% reported to the caller rather than propagating the master's abnormal exit.
%%
%% Returns:
%%   {error_ok, Reason} when application:start returns an {error, Reason} tuple
%%                       (the survivable, OTP-faithful outcome);
%%   {fail, started}    if it unexpectedly returned ok;
%%   {fail, Other}      for any other shape.
-module(b1b_badboot_driver).
-export([run/0]).

app_resource() ->
    {application, b1b_badboot_app, [
        {description, "B1b crash-before-ack regression fixture"},
        {vsn, "1.0.0"},
        {applications, []},
        {env, []},
        {mod, {b1b_badboot_app, []}}
    ]}.

run() ->
    ok = application:load(app_resource()),
    case application_controller:start_application(b1b_badboot_app, temporary) of
        {error, Reason} -> {error_ok, Reason};
        ok -> {fail, started};
        Other -> {fail, Other}
    end.
