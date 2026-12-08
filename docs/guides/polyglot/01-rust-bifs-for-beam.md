# Rust functions for BEAM callers

Give a parcel application a Rust function that checks how much weight a box
can still hold. Erlang and Elixir will call it like any other module function
and pattern-match on either the remaining capacity or an overweight parcel.

## Export a typed function

If you're starting on the BEAM side, use the native crate in the
[Erlang, Elixir, or Gleam starter](../start/03-start-from-beam.md).
Add `mod parcel_bifs;` to `native/service/src/lib.rs`. This declares a Rust
module whose source file is `parcel_bifs.rs`. Create that file beside
`lib.rs` and put the following definitions in it. For a crate of
your own, the Cargo dependency is `dreamvm = "0.1"`.

```rust
use dreamvm::bif::bif;
use dreamvm::codec::Encode;

#[derive(Debug, PartialEq, Encode)]
pub enum CapacityError {
    Overweight,
}

#[bif(module = "parcel_math")]
pub fn remaining(limit: u64, weight: u64) -> Result<u64, CapacityError> {
    limit.checked_sub(weight).ok_or(CapacityError::Overweight)
}
```

A BIF is a built-in function. The `#[bif]` attribute registers the Rust
function under a BEAM module name. Its signature gives the arity (number of
arguments) and tells DREAM to decode both values as unsigned 64-bit
integers. Try the calls in the
starter's `dreamvm dev` shell.

```erlang
{ok, 7} = parcel_math:remaining(10, 3).
{error, overweight} = parcel_math:remaining(10, 11).
```

```elixir
{:ok, 7} = :parcel_math.remaining(10, 3)
{:error, :overweight} = :parcel_math.remaining(10, 11)
```

Both calls returned normally. Rust's `pub enum` declares a public type
with a choice of variants. `#[derive(...)]` generates trait implementations,
including the encoder that turns `Overweight`, a unit variant (no fields),
into the atom `overweight`, a symbolic name. DREAM wraps the Rust `Result`
in an `ok` or `error` tuple. A negative input raises `badarg`, BEAM's
invalid-argument error, before the weight calculation runs.

## Choose a byte representation and an exception

Suppose a scanner sends a label as a binary (a byte buffer) with the format version
in its first byte. Older scanners send a list of byte integers. The `elixir` attribute
gives these functions the alias `MyApp.Native` in Elixir. Erlang uses its
full module atom, quoted as `'Elixir.MyApp.Native'`.

```rust
# use dreamvm::bif::bif;
use dreamvm::bif::BifErr;
use dreamvm::codec::{ByteList, Bytes};

#[bif(elixir = "MyApp.Native")]
pub fn version(label: Bytes) -> Result<u8, BifErr> {
    label.as_slice().first().copied().ok_or(BifErr::BadArg)
}

#[bif(elixir = "MyApp.Native")]
pub fn pack(label: ByteList) -> Bytes {
    Bytes::from(label.into_vec())
}
```

```erlang
<<1, 42>> = 'Elixir.MyApp.Native':pack([1, 42]).
1 = 'Elixir.MyApp.Native':version(<<1, 42>>).
```

```elixir
<<1, 42>> = MyApp.Native.pack([1, 42])
1 = MyApp.Native.version(<<1, 42>>)
```

The version comes back as the integer `1`. With `Result<T, BifErr>`, success
returns `T` directly and failure raises an exception in the caller. An empty
binary raises Erlang's `error:badarg`, which Elixir presents as `ArgumentError`.

Use `Bytes` for a BEAM binary and `ByteList` for a proper list of integers
from 0 through 255 (the list ends in `[]`). A bare `Vec<u8>`, Rust's
growable byte vector, leaves that choice ambiguous in a BIF signature.

## Move a long call off the scheduler

A short calculation such as `remaining/2` runs on the BEAM scheduler thread.
For a whole batch, `dirty_cpu` moves the computation to a dedicated pool
of OS threads outside the cooperative BEAM schedulers. The worker takes
owned bytes, moved or copied out of the caller's heap, and returns a
`usize`, Rust's unsigned type for lengths and indexes.

```rust
# use dreamvm::{bif::bif, codec::Bytes};
#[bif(module = "parcel_math", schedule = "dirty_cpu")]
pub fn line_breaks(batch: Bytes) -> usize {
    batch.as_slice().iter().filter(|&&b| b == b'\n').count()
}
```

```erlang
2 = parcel_math:line_breaks(<<"A\nB\n">>).
```

```elixir
2 = :parcel_math.line_breaks("A\nB\n")
```

The caller waits for the count while other processes can use its scheduler.
Use `schedule = "dirty_io"` to send bounded blocking I/O, such as a file
read, to its own OS thread pool.

## Inspect a raw term and test its failure

Use a raw BIF when you need the original term (any BEAM value). Here `field_count/1` reads a
map's size without decoding its keys or values. If a caller passes anything
else, the exception names the exact value it received.

```rust
# use dreamvm::bif::bif;
use dreamvm::bif::{BifEnv, BifFailure, BifVal, TermView};

#[bif(module = "fast", raw, arity = 1)]
pub fn field_count<'call>(
    env: &mut BifEnv<'_, 'call>,
    args: &[BifVal<'call>],
) -> Result<BifVal<'call>, BifFailure<'call>> {
    let TermView::Map(fields) = env.view(args[0]) else {
        return Err(BifFailure::BadMap(args[0]));
    };
    Ok(env.encode(&fields.len())?)
}
```

```erlang
1 = fast:field_count(#{weight => 3}).
```

```elixir
1 = :fast.field_count(%{weight: 3})
```

The `&[...]` parameter borrows a slice of the arguments. The `&mut`
parameter gives the function a mutable reference to the environment so
it can encode the result. The lifetime `'call` ties these values to this
invocation, and `?` returns early on error. To check the exception's value,
put this test beside the BIF. The Rust type hint `::<i64>` tells the
harness to decode a signed 64-bit integer.

```rust,ignore
#[test]
fn bad_map_keeps_the_input() {
    use dreamvm::bif::{BifErr, BifTestHarness};

    let culprit = BifTestHarness::run::<i64>(|env| {
        let input = env.encode(&42_i64).map_err(|_| BifErr::SystemLimit)?;
        match field_count(env, &[input]) {
            Err(BifFailure::BadMap(term)) => Ok(term),
            _ => panic!("expected badmap with the original input"),
        }
    });
    assert_eq!(culprit, Ok(42));
}
```

Run `cargo test` from the native crate directory. The harness supplies a
fresh heap and decodes the offending term without starting a VM. For typed
BIFs you can call the function directly in a Rust test, for example
`assert_eq!(remaining(10, 11), Err(CapacityError::Overweight))`.

## Give module discovery a companion

A direct native call needs the linked Rust function. Tools that load or
inspect a module by name also need a compiled `.beam` file with its exports.

Leave the starter manifest as generated to discover public BIF modules
automatically. To choose exactly which ones get companion files, set
`companion_modules` in the existing `[rust]` section of `dreamvm.toml`.
This list covers the starter and the functions you just added.

```toml
[rust]
manifest = "native/service/Cargo.toml"
companion_modules = ["dreamvm_math", "parcel_math", "Elixir.MyApp.Native", "fast"]
```

Include any other native modules you want tools to discover. You can check
the result from either language after building with those companions.

```erlang
{module, parcel_math} = code:ensure_loaded(parcel_math).
true = erlang:function_exported(parcel_math, remaining, 2).
```

```elixir
{:module, :parcel_math} = Code.ensure_loaded(:parcel_math)
true = function_exported?(:parcel_math, :remaining, 2)
```

When Rust needs to invoke a function supplied by its caller, continue with
[callbacks on the calling process](02-reentrant-bifs-and-closures.md).
