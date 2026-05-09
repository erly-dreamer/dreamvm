# rizer-appup test fixtures

ETF fixture corpus for the `rizer-appup` real-fixture round-trip tests.

## Contents

`appup_fixtures.toml` -- TOML oracle file with hex-encoded ETF blobs,
one per `.appup` source file. Each entry is the result of calling OTP's
`file:consult/1` on the source file and encoding the term with
`term_to_binary/1`.

## Regeneration

```
cargo xtask gen-appup-fixtures
```

Requires OTP (Erlang) on PATH. The toolchain version is pinned in
`mise.toml` at the workspace root.

## Source files

OTP-shipped (version placeholder `%VSN%` substituted at generation time):

| Fixture    | OTP application | Version | Notes                        |
|------------|-----------------|---------|------------------------------|
| kernel     | kernel          | 10.5    | restart_new_emulator only    |
| stdlib     | stdlib          | 7.2     | restart_new_emulator only    |
| sasl       | sasl            | 4.3     | restart_new_emulator only    |
| ssh        | ssh             | 5.4     | has load_module instructions |

Hand-crafted (cover instruction variants the OTP corpus does not):

| Fixture                 | Notes                                                |
|-------------------------|------------------------------------------------------|
| handcrafted_high_level  | All 8 update arities, load_module, add/delete module,|
|                         | add/remove/restart application, regex version match  |
| handcrafted_low_level   | All 14 low-level instructions including              |
|                         | point_of_no_return, restart_emulator, load_object_code,|
|                         | load, remove, purge, suspend (with timeouts),        |
|                         | code_change (up+down), resume, stop, start,          |
|                         | sync_nodes (explicit + MFA), apply                   |
