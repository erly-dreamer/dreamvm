# erly-release

Answer "which applications are in this release?" from a Rust build check.
erly-release reads the same release metadata that Erlang's packaging tools
write, without booting the release or embedding a VM.

An OTP release groups versioned applications with the Erlang runtime they
target. Its `.rel` file is text containing one Erlang term, so a tool can
read the manifest before unpacking the application code.

## Quick start

Add `erly-release` to your `Cargo.toml`.

```toml
[dependencies]
erly-release = "0.1"
```

Read the runtime version and the first application from a release manifest.

```rust
use erly_release::from_rel_source_bytes;

fn main() {
    let manifest = br#"{release, {"inventory", "1.0"}, {erts, "14.0"},
        [{kernel, "9.0"}, {stdlib, "5.0"}]}."#;
    let release = from_rel_source_bytes(manifest).unwrap();

    assert_eq!(release.name, "inventory");
    assert_eq!(release.erts_vsn, "14.0");
    assert_eq!(release.applications[0].name.as_str(), "kernel");
    assert_eq!(release.applications[0].vsn, "9.0");
}
```

The runtime and the applications have independent versions. The parsed
list keeps the order in the manifest, which makes it easy to show what
changed between two builds.

## Other release files

- `App` describes an application's `.app` resource. `BootScript` and
  `Relup` represent boot instructions and release upgrade plans.
- `SysConfig` and `VmArgs` cover application settings and VM arguments.
  `read_releases` reads the installed release registry.
- Enable `tarball` to inspect an archive. Decompress a gzip wrapper with
  `decompress_if_gzip`, then pass the tar bytes to `from_tarball_bytes`.
- The `project` feature adds project metadata and discovery for tools
  working with a source checkout.

The parsers are pure Rust and forbid unsafe code. Byte-oriented functions
work in memory, while registry and project helpers can access the filesystem.

Licensed under `Apache-2.0`.
