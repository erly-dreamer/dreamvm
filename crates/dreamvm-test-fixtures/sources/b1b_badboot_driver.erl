%% B1b regression driver: boot an application whose start/2 fails, asserting
%% application:start yields {error, _} rather than faulting the booting process.
%%
%% This pins the crash-before-ack path of the application_master protocol: the
%% master EXITs abnormally before acking, boot/4 (which traps exits) catches the
%% link death and returns {error, Reason}. If boot/4 did NOT trap exits, the
%% abnormal master death would propagate over the spawn_link and KILL this
%% driver -- the run would fault instead of returning {error_ok, Reason}.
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
