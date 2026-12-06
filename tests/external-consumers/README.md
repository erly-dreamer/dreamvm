# External consumer fixtures

These crates compile DREAM's public Rust entry points outside the main Cargo
workspace. They cannot accidentally use DREAM's own direct dependencies.

- `native-sdk` exercises the documented one-dependency SDK path.
- `native-capability-requester` independently compiles and runs the renamed
  facade with only `native-processes`, including concurrent VM isolation and
  exhaustive call/send error handling that stays valid when another package
  enables `beam`.
- `beam-capability-requester` enables the additive `beam` capability in the
  same workspace, proving that Cargo feature unification remains valid.
- `nif-component` keeps the lower-level `dreamvm-nif` path honest for authors
  who intentionally use that component directly.
- `facade-dependency-kinds` proves a dev-only component dependency cannot
  redirect macros used by a library that depends on the SDK facade.
- `embedded-child-tools` proves a custom Rust embedder can expose its bundled
  language tools to Mix tasks and other VM-spawned child programs without host
  tool installations, using only the facade's `toolchain` feature.
- `test-facade-consumer` proves test helpers expose their public return types
  through the `dreamvm-test` facade alone.
- `linked-rustler` loads a committed wrapper through the public VM builder
  and runs normal/dirty callbacks, exceptions, resource identity, independent
  resource monitors and final-owner cancellation from a Rustler-only
  application crate. Old local calls and resource callbacks retain their
  exact activation across wrapper replacement. Its held dirty-call control
  kills the original caller before releasing the admitted body, then retains
  the resource through an old-generation binary owner until final destruction.
  Failed load callbacks preserve their accepted sends and the committed BEAM
  fallback, then a valid retry admits registered resources.
- `rustler-feature-default` proves the Rustler shim's default feature chain
  resolves for an external consumer.
- `rustler-feature-requester` proves the supported explicit Rustler features
  and their public module paths resolve together.
- `rustler-allocator-declined` is excluded from the workspace because the
  check proves Cargo rejects Rustler's unsupported `allocator` feature.

Run the same check used by CI:

```sh
just check-sdk-consumer
```
