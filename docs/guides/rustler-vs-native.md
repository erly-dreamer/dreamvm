# Choose Rustler or DREAM-native Rust

This is a source and API choice for a future selected native integration. The
C1 runtime does not yet register linked BEAM-callable Rust entries or execute
generated native code. Its focused tests cover the selected codecs and exact
resource ownership; see [Native functions](native-functions.md).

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

The [ported-NIF directory](../../examples/ported-nif/) retains stock OTP
Rustler source and a corpus. It is the reference input for a future selected
runtime port. The
[Rustler compatibility report](../reference/rustler-compatibility-report.md)
lists the supported API subset; the
[native function reference](../reference/rust-sdk/native-functions.md) gives
the DREAM-specific contracts.
