# AppUp test fixtures

## Contents

`appup_fixtures.toml` is a retained OTP 29 corpus with hex-encoded ETF blobs,
one per `.appup` source file. Each entry is the result of calling OTP's
`file:consult/1` on the source file and encoding the term with
`term_to_binary/1`.

The source inputs are in `crates/xtask/oracles/appup/src/`. To replace an
entry, consult that source with the pinned OTP and hex-encode the result
of `term_to_binary/1`.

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
