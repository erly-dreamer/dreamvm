{application, bundle_probe,
 [{description, "Bundled application probe"},
  {vsn, "1.0.0"},
  {modules, [bundle_probe]},
  {registered, []},
  {applications, [kernel, stdlib, dependency_probe]}]}.
