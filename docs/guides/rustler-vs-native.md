# Choose Rustler or DREAM-native Rust

Use DREAM-native lexical callbacks for new DREAM-specific Rust functions.
Use the supported Rustler shim when the same source must also run on standard
Erlang/OTP. Both paths register functions linked into the application executable;
Rustler wrappers activate callbacks through their exact module load transaction.
See [Native functions](native-functions.md).

| Need | Choose | Reason |
| --- | --- | --- |
| One Rust crate must also run on standard Erlang/OTP | Rustler 0.37.4 compatibility shim | Keeps the upstream source and BEAM wrapper shape within the supported shim subset. |
| DREAM-specific typed values and process context | `dreamvm-native` | Uses DREAM's `#[bif]`, typed codec, and selected ownership APIs. |
| A long-lived Rust service with a pid and mailbox | Native process home | A function call cannot own state or wait for messages. |
| General C NIF ABI or dynamic `.so` loading | A separate process or another runtime | DREAM does not load C NIF binaries. |

Both in-process Rust paths share the VM's address space. A panic boundary can
turn an unwinding callback panic into a BEAM failure, but it does not isolate
unsafe memory corruption or a process-global failure. Use an OS process when
that isolation is required.

The [ported-NIF example](../../examples/ported-nif/) keeps one Rustler source
for stock OTP and an assembled DREAM application. Follow the
[comparison workflow](../reference/rust-sdk/native-functions.md#current-examples-and-evidence)
to build it and run the same callback probes on both runtimes. The
[Rustler compatibility report](../reference/rustler-compatibility-report.md)
lists the supported API subset; the
[native function reference](../reference/rust-sdk/native-functions.md) gives
the DREAM-specific contracts.
