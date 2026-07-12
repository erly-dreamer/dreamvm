# External consumer fixtures

These crates compile DREAM's public Rust entry points outside the main Cargo
workspace. They cannot accidentally use DREAM's own direct dependencies.

- `native-sdk` exercises the documented one-dependency SDK path.
- `nif-component` keeps the lower-level `dreamvm-nif` path honest for authors
  who intentionally use that component directly.
- `facade-dependency-kinds` proves a dev-only component dependency cannot
  redirect macros used by a library that depends on the SDK facade.

Run the same check used by CI:

```sh
just check-sdk-consumer
```
