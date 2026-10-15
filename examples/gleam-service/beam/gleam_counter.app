{application, gleam_counter,
 [{description, "Gleam calls a serialized Rust counter"},
  {vsn, "0.1.0"},
  {modules, [gleam_counter_app, gleam_counter_sup]},
  {registered, [gleam_counter, gleam_counter_sup]},
  {applications, [kernel, stdlib]},
  {mod, {gleam_counter_app, []}}]}.
