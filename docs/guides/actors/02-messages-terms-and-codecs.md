# Messages, terms, and codecs

Let Erlang and Elixir customers ask a Rust catalog for a price and pick the
quantity out of the reply. If an older catalog sends the same data in a
different shape, Rust can read the original reply without placing the order
again.

## Match a catalog item and a quote

A **term** is any BEAM value. An **atom** names something symbolically, such
as the tag identifying a quote. A **binary** holds a buffer of bytes, while a
**charlist** holds a list of character code points. Rust's `Encode` writes a term and `Decode` reads one. A `Request`
also names the type a caller expects back. Here a client sends a quantity and
gets an integer number of cents.

```rust
use dreamvm::prelude::*;

#[derive(Encode, Decode)]
struct Item {
    sku: String,
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(u64)]
struct Quote {
    quantity: u32,
}

#[derive(Encode, Decode)]
enum Availability {
    SoldOut,
    InStock(u32),
}
```

A named struct like `Item` gives each field a key. On `Quote`,
`#[term(tuple)]` puts the tag first and the fields in declaration order. An
Erlang client collecting orders can pick out just the quantities for books.

```erlang
Orders = [{#{sku => <<"book">>}, {quote, 3}}].
[Qty || {#{sku := <<"book">>}, {quote, Qty}} <- Orders].
```

In Elixir the leading colon marks an atom. The
shorthand `sku:` uses the atom `:sku` as a map key.

```elixir
orders = [{%{sku: "book"}, {:quote, 3}}]
for {%{sku: "book"}, {:quote, qty}} <- orders, do: qty
```

Both expressions return `[3]`. A client can match the SKU even if a newer
catalog adds a price field to the map. A tagged tuple has a fixed length,
so adding a field changes the pattern.

`Availability::InStock(8)` uses the same tuple convention, giving Erlang
`{in_stock, 8}` and Elixir `{:in_stock, 8}`. An enum variant with no fields,
like `SoldOut`, is just the atom `sold_out` in Erlang or `:sold_out` in Elixir.

## Choose keys that match the sender

An external catalog may supply a binary key named "sku". Tell the derive to
read and write that shape. For a fixed protocol atom such as a success tag,
Rust's `atom("ok")` is a `const fn` and accepts a static string.

```rust
#[derive(Encode, Decode)]
#[term(keys = "binary")]
struct CatalogRow {
    sku: String,
}

const OK: Atom = atom("ok");
```

| Rust value | Erlang | Elixir |
| --- | --- | --- |
| `CatalogRow { sku: "book".into() }` | `#{<<"sku">> => <<"book">>}` | `%{"sku" => "book"}` |
| `(OK, 750_u64)` | `{ok, 750}` | `{:ok, 750}` |

Keep customer-supplied names and SKUs as strings or binaries. Atoms live in a
VM-wide table, so reserving them for a fixed vocabulary keeps its size bounded.

## Choose a binary or a list of bytes

The same two letters can arrive in two different containers. Use `Bytes` for
a BEAM binary, `String` for a binary that must be UTF-8, and
`dreamvm::codec::ByteList` for a list of integers in the range 0 to 255.

| Rust | Erlang | Elixir |
| --- | --- | --- |
| `Bytes::copy_from_slice(b"hi")` | `<<"hi">>` | `"hi"` |
| `ByteList::copy_from_slice(b"hi")` | `"hi"` | `~c"hi"` |

Both charlists in the second row contain the integers 104 and 105.
A general Unicode charlist can contain code points above 255. Decode that
case as `Vec<u32>`. On a derived `Vec<u8>` field, use `#[term(byte_list)]`
to opt into a byte list explicitly.

## Read the reply you already have

Suppose a label printer used to return a byte list and now returns a binary.
Ask for `Bytes` first. If result decoding fails, `DecodeFailure::fallback_decode`
can try the older shape on the exact returned term.

In the [Rust starter](../start/02-start-from-rust.md), keep the Tokio
dependency and enable the interpreter alongside `actors` in `Cargo.toml`.

```toml
dreamvm = { version = "0.1", default-features = false, features = ["actors", "beam-core"] }
```

Replace `src/main.rs` with this helper and the entry point below.

```rust
use dreamvm::prelude::*;
use dreamvm::codec::ByteList;

fn label_bytes(reply: Result<Bytes, EvalError>) -> Result<Bytes, Box<dyn std::error::Error>> {
    match reply {
        Ok(bytes) => Ok(bytes),
        Err(EvalError::ResultDecode(failure)) => {
            let old = failure.fallback_decode::<ByteList>()?;
            Ok(Bytes::from(old.into_vec()))
        }
        Err(error) => Err(error.into()),
    }
}
```

To exercise the older shape on a running node with BEAM support, use
Erlang's `binary_to_list(<<"hi">>)` or Elixir's `:erlang.binary_to_list("hi")`
as the producer. This built-in function needs no additional module files.

```rust
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node();
    let input = Bytes::copy_from_slice(b"hi");
    let timeout = std::time::Duration::from_secs(2);
    let reply = node.eval::<Bytes>("erlang", "binary_to_list", (input,), timeout).await;
    assert_eq!(label_bytes(reply)?.as_slice(), b"hi");
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

The function returned a list, yet the caller recovered both bytes. In the
printer application that means printing the label only once. For a malformed
nested reply, `failure.path()` identifies the field or index where decoding failed,
and `failure.raw_term()` lets you inspect the original value.

Use the [codec reference](../../reference/rust-sdk/terms-and-codec.md) for
optional fields, renamed tags, and other wire shapes. Next, [supervision and
failure](03-supervision-and-failure.md) covers what the caller sees if the
worker exits before it can reply.
