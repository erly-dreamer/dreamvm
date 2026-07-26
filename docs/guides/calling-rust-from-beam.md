# Call Rust from BEAM code

Erlang, Elixir, and Gleam code running on DREAM can call Rust without a bridge
layer, a port, or a NIF `.so`. The Rust appears as an ordinary module function
or an ordinary process, and callers use the syntax they already use. This guide
covers that direction. For the opposite one (Rust calling into BEAM code),
read [Call BEAM code from Rust](calling-beam-from-rust.md).

## First decide: a function, or a process?

This is the choice that shapes everything else, and it is the same choice you
would make between writing a function and writing a `gen_server` in Erlang.

| You want | Write | Callers use |
| --- | --- | --- |
| A short computation that returns a value | a **native function** | `native_math:scale([1,2], 2)` |
| Something that owns state, waits, or should be supervised | a **native process** | `gen_server:call(Pid, Request)` |

A native function runs *as part of* the BEAM process that called it, the same
way `lists:reverse/1` does. It has no pid, no mailbox, and no lifetime of its
own. A native process has all three, and to the rest of the system it is
indistinguishable from a process written in Erlang.

If you are unsure, start with a function. Move to a process when you notice you
want to keep something between calls.

## Write a native function

Name the BEAM module once, then mark each callable function. DREAM calls a
function implemented by the runtime a **BIF**, or built-in function, the same
word OTP uses for `length/1` and friends:

```rust
use dreamvm_native::bif::{bif, bif_module};

bif_module!("native_math");

#[bif]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}
```

The BEAM function name comes from the Rust function name, and the arity comes
from the parameters, so that declares `native_math:scale/2`. Erlang calls it
with no ceremony:

```erlang
[6, 0, -8] = native_math:scale([-3, 0, 4], -2).
```

The signature names `Vec<i64>` and `i64` directly. DREAM converts between BEAM
terms and Rust types for you, using the same codec the rest of the SDK uses, so
the body never unpacks a raw term. Elixir modules use their prefixed atom name
here too, so `bif_module!("Elixir.MyApp.Native")` is callable as
`MyApp.Native.scale/2` from Elixir.

If a caller passes the wrong shape, the body does not run. The call raises the
ordinary `badarg` exception, and DREAM's exception formatter points back to the
native function and argument that failed:

```text
in function native_math:scale/2
   called as native_math:scale(not_a_list, 2)
   *** argument 1: Rust type Vec<i64>: expected list, got atom "not_a_list"
```

The diagnostic first names the Rust parameter type from the source signature,
then explains the incompatible BEAM shape. Derived structs and enums keep the
path into a nested value too, so a message can identify a field or list element
rather than only saying that the whole argument was invalid. The exception
reason remains `badarg`, so ordinary BEAM error matching does not change.

Because the function runs inside its caller, keep it short. It must not block,
sleep, wait for a message, or perform long I/O; doing so stalls the BEAM
process that called it and the scheduler running it. Work that needs to wait
belongs in a process.

The [native extension example](../../examples/native-extension/) is the
complete version: three functions, opaque Rust state that BEAM code holds
across calls, and configuration read from the live application environment.

## Write a native process

A native process is a Rust type with typed callbacks. Declare the requests it
answers, implement `handle_call`, and register it so BEAM code can start one:

```rust
/// The Erlang tuple `{increment, By}`.
#[derive(Clone, Decode, Encode, Request)]
#[reply(CounterReply)]
enum CounterCall {
    Increment(i64),
}

impl HandleCall<CounterCall> for Counter {
    fn handle_call(
        &mut self,
        request: CounterCall,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CounterReply> {
        let CounterCall::Increment(by) = request;
        self.value += by;
        TypedCallReply::Reply(CounterReply::Count(self.value))
    }
}

register_native_typed_gen_server!(erlang_counter, Counter, Counter::from_beam_args);
```

Erlang starts it and calls it exactly as it would any `gen_server`:

```erlang
{ok, Counter} = dreamvm:spawn_native(erlang_counter, [], counter),

%% Counter is a normal pid. The implementation happens to be Rust, but the
%% caller uses the same request and reply tuples as any Erlang gen_server.
{count, First} = gen_server:call(Counter, {increment, 40}).
```

Note what is *not* there: no encoding step, no bridge module, no special call
function. The derived Rust enums describe the same tagged tuples the Erlang
side writes by hand, and `gen_server:call/2` is the real OTP protocol.

Because it is a real process, everything you expect from one works. It can be
registered under a name, linked, monitored, and supervised. An ordinary Elixir
supervisor can start it and restart it after a crash, which is what the
[supervised counter example](../../examples/supervised-counter/) demonstrates.
The [Erlang](../../examples/erlang-interop/) and
[Gleam](../../examples/gleam-interop/) examples show the same service from
those languages.

## Get the Rust into the running system

Rust reaches the VM by being **compiled into the executable**. DREAM does not
dynamically load a `.so`, so there is no `load_nif` step and no shared library
to ship alongside your release. There are two assembly paths, and which one you
use depends on who owns the executable.

**Your BEAM project owns it.** Describe the application and the Rust crates in
a `dream.build.toml`, then build:

```toml
[runtime]
profile = "otp"

[[beam_projects]]
kind = "rebar3"

[native]
crates = [
  { name = "erlang-interop-native", path = "native/counter" },
]
```

```console
dreamvm build --manifest dream.build.toml --output build/bin/my-app
```

That produces a single executable containing your compiled BEAM application,
the linked Rust, and the runtime they need. It runs on a machine with no Erlang
installation. rebar3, Mix, and Gleam projects all work this way; see the
[assembly guide](../rust-interop/07-assembly.md).

**A Rust program owns it.** If the entry point is `main.rs` and the BEAM code
is a component of a Rust application, the Rust binary embeds the VM and its
modules instead. The Rust side is already linked by definition. See
[embedded rules](../../examples/embedded-rules/) and
[Embedding DREAM](../rust-interop/14-embedding.md).

Either way, the Rust source and the BEAM-visible names are identical. Only the
packaging differs.

## Know what you are signing up for

A native function's cost is charged to the calling BEAM process. By default
each call counts as one unit of scheduler work, which is right for a short
function. When the work scales with input size, say so, and the scheduler will
account for it fairly against other processes:

```rust
#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 { … }
```

In-process Rust is not a sandbox. Native code shares the VM's address space, so
a panic or a memory error in Rust is a problem for the whole VM in a way that a
crashing Erlang process is not. DREAM's typed boundary removes whole categories
of mistake (you are not hand-decoding terms or managing term lifetimes), but
it cannot contain arbitrary unsafe behavior. Work that must not be able to take
down the VM belongs in a separate OS process.

## If you already have a Rustler NIF

DREAM ships a compatibility shim targeting Rustler 0.37.4, so an existing crate
can often keep its source unchanged and run on both standard Erlang/OTP and
DREAM. That source portability is the shim's specific advantage; if you do not
need it, the native path above gives you more of DREAM's runtime.

Read [Rustler or DREAM-native?](rustler-vs-native.md) for the decision, and the
[ported NIF example](../../examples/ported-nif/) for one Elixir wrapper running
against both.

## Where to go next

- [Native extension example](../../examples/native-extension/): functions,
  Rust state, and live configuration.
- [Writing native functions](../rust-interop/19-native-functions.md): the
  complete reference for both authoring doors, scheduling, and limits.
- [Choose where native Rust runs](../rust-interop/01-tiers.md): picking a
  process home once you have a process.
- [Call BEAM code from Rust](calling-beam-from-rust.md): the other direction.
