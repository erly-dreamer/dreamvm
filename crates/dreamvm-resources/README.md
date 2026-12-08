# dreamvm-resources

Use `Resource<T>` when a BEAM process needs to hold a Rust value such as a
cursor between calls. Erlang or Elixir can keep the opaque handle in process
state or send it in a message. The recipient refers to the same Rust value,
so even a large buffer can stay where it was allocated.

A NIF is a native function that BEAM code can call. Implement
`NifResource` to give the value a resource name
and a live-instance counter. If your application uses the `dreamvm` SDK, its
[`resources` module](https://docs.rs/dreamvm/0.1/dreamvm/resources/index.html)
also provides a `#[resource]` attribute that writes this implementation for you.

## Share and close a cursor

To use the handle directly, add this dependency to `Cargo.toml`.

```toml
[dependencies]
dreamvm-resources = "0.1"
```

```rust
use dreamvm_resources::{NifResource, Resource, ResourceError};
use std::sync::atomic::AtomicUsize;

struct Cursor {
    position: usize,
}

impl NifResource for Cursor {
    const RESOURCE_NAME: &'static str = "cursor";

    fn live_count() -> &'static AtomicUsize {
        static LIVE: AtomicUsize = AtomicUsize::new(0);
        &LIVE
    }
}

fn main() -> Result<(), ResourceError> {
    let reader = Resource::new(Cursor { position: 0 });
    let writer = reader.clone();
    writer.with_value_mut(|cursor| cursor.position += 1)?;
    assert_eq!(reader.with_value(|cursor| cursor.position)?, 1);
    writer.close();
    assert_eq!(
        reader.with_value(|cursor| cursor.position),
        Err(ResourceError::AlreadyClosed)
    );
    Ok(())
}
```

The reader saw the writer advance the cursor because both handles share one
allocation. Closing either handle releases the value, and further attempts to
borrow it report that it's closed.

A resource can also follow ordinary reference counting. Once the last Rust
handle and the last BEAM reference are gone, the value is dropped. If a
particular BEAM process owns the cursor, use `Resource::new_owned` to attach
an `OnOwnerDown` cleanup hook to that process. The [SDK reference](https://github.com/erly-dreamer/dreamvm/blob/main/docs/reference/rust-sdk/terms-and-codec.md)
shows how to bind the owner, and the [resource API](https://docs.rs/dreamvm-resources/0.1)
describes what happens if the owner has already exited.
