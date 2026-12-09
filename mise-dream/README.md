# Install DREAM with mise

## Use a prebuilt release in an Erlang or Elixir project

Replace the `erlang` and `elixir` entries in your project's `mise.toml` with
`dream = "0.1.0"`. DREAM bundles the Erlang/OTP 29.1.2 and Elixir 1.20.5
standard libraries and provides `erl`, `erlc`, `escript`, `elixir`,
`elixirc`, `iex`, and `mix`. Keep separate tool entries for rebar3
(`rebar` in mise) or `gleam` if your project uses them.

```toml
[tools]
dream = "0.1.0"
```

Prebuilt releases support Linux x86_64 and ARM64 with glibc, and macOS ARM64.
The plugin needs `curl` or `wget` for downloads, `jq` or `python3` for release
discovery, and `sha256sum` or `shasum` to verify the archive.
The plugin lives in the DREAM repository. Fetch its directory from GitHub
and link it once.

```sh
plugin_checkout="$HOME/.local/share/dreamvm-plugin"
git clone --depth=1 --filter=blob:none --sparse https://github.com/erly-dreamer/dreamvm.git "$plugin_checkout"
git -C "$plugin_checkout" sparse-checkout set mise-dream
mise plugins link dream "$plugin_checkout/mise-dream"
```

From your project's directory, install the pinned release and check the
launchers. The plugin verifies the archive against the published SHA-256
checksum before installing.

```sh
mise install
mise exec -- erl -version
mise exec -- elixir --version
```

Check dependencies that load C NIFs (`.so` native extensions) before
switching. DREAM does not supply Erlang's C NIF ABI. See the
[known limitations](../docs/reference/known-limitations.md).

## Build from a local source checkout

From a full DREAM checkout with a C compiler and linker, review the
repository's `mise.toml` and install the pinned build tools. Use
`DREAM_SOURCE_BUILD=1` to select the checkout's version and build it locally.

```sh
mise trust
mise install
mise plugins link --force dream ./mise-dream
DREAM_SOURCE_BUILD=1 mise ls-remote dream
DREAM_SOURCE_BUILD=1 mise install --force dream@0.1.0
mise exec dream@0.1.0 -- dreamvm erl --version
```

Use the version in the checkout's root `Cargo.toml` if it differs. Rerun the
install command after editing the source to rebuild the installed version.
A linked checkout also builds its matching version when the default release
download returns HTTP 404. The plugin reports this fallback in the install log.

The checkout's own `mise.toml` still activates its Erlang and Elixir build
tools. To select a DREAM launcher explicitly, use its installed path.

```sh
"$(mise where dream@0.1.0)/bin/erl" -version
```

## Release source overrides

Set `DREAM_GITHUB_REPO` to an `owner/repo` to select a GitHub mirror.
`GITHUB_TOKEN` or `GH_TOKEN` can authenticate release discovery.
For local testing, point `DREAM_RELEASES_JSON_FILE` at a GitHub Releases
JSON response and `DREAM_RELEASE_BASE_URL` at the directory serving the
archive and `SHA256SUMS`. Use a `file://` URL with `curl` for local files.
Setting `DREAM_GITHUB_REPO` or `DREAM_RELEASE_BASE_URL` disables the automatic
source build on HTTP 404.
