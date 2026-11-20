{application, boot_refusing_app,
 [{description, "Refuses to start, for DREAM boot tests"},
  {vsn, "1.0.0"},
  {modules, [boot_refusing_app]},
  {registered, []},
  {applications, [kernel, stdlib]},
  {mod, {boot_refusing_app, []}}]}.
