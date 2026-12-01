#!/usr/bin/env bash
# Regression for ordinary Cargo library artifacts copied between worktrees.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
invalidate="${script_dir}/invalidate-relocated-cargo-package.sh"
scratch="$(mktemp -d "${HOME}/dream-relocated-cache-test.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

source_workspace="${scratch}/source"
relocated_workspace="${scratch}/relocated"
source_target="${scratch}/source-target"
relocated_target="${scratch}/relocated-target"
pending_marker="${relocated_target}/.dreamvm-relocated-cargo-invalidation-pending"

mkdir -p \
    "$source_workspace/path-fixtures/src" \
    "$source_workspace/consumer/src" \
    "$source_workspace/warm-cache/src"

cat >"$source_workspace/Cargo.toml" <<'EOF'
[workspace]
members = ["path-fixtures", "consumer", "warm-cache"]
resolver = "2"
EOF
cat >"$source_workspace/path-fixtures/Cargo.toml" <<'EOF'
[package]
name = "path-fixtures"
version = "0.0.0"
edition = "2021"
EOF
cat >"$source_workspace/path-fixtures/src/lib.rs" <<'EOF'
pub fn manifest_dir() -> &'static str {
    env!("CARGO_MANIFEST_DIR")
}
EOF
cat >"$source_workspace/consumer/Cargo.toml" <<'EOF'
[package]
name = "consumer"
version = "0.0.0"
edition = "2021"

[dev-dependencies]
path-fixtures = { path = "../path-fixtures" }
EOF
cat >"$source_workspace/consumer/src/lib.rs" <<'EOF'
pub fn consumer_manifest_dir() -> &'static str {
    env!("CARGO_MANIFEST_DIR")
}

#[cfg(test)]
mod tests {
    #[test]
    fn dependency_uses_this_workspace() {
        let expected = std::path::Path::new(super::consumer_manifest_dir())
            .parent()
            .unwrap()
            .join("path-fixtures");
        assert_eq!(std::path::Path::new(path_fixtures::manifest_dir()), expected);
    }
}
EOF
cat >"$source_workspace/warm-cache/Cargo.toml" <<'EOF'
[package]
name = "warm-cache"
version = "0.0.0"
edition = "2021"
EOF
cat >"$source_workspace/warm-cache/src/lib.rs" <<'EOF'
pub fn remains_warm() -> bool {
    true
}
EOF

# Pre-create `<target>/tmp` just like `cargo-tmp-dir.sh` and `agent-pool-reset.sh`
# do before Cargo first runs, so Cargo itself does not create `CACHEDIR.TAG`.
mkdir -p "$source_target/tmp"

cargo test --quiet \
    --manifest-path "$source_workspace/Cargo.toml" \
    --target-dir "$source_target" \
    --workspace \
    >/dev/null

mkdir -p "$relocated_workspace"
cp -a "$source_workspace/." "$relocated_workspace/"
cp --reflink=auto -a "$source_target" "$relocated_target"
: >"$pending_marker"

# Model an ordinary consumer rebuilt for a slot while its copied dependency
# remains fresh. Its current path makes the stale dependency observable.
touch "$relocated_workspace/consumer/src/lib.rs"
if cargo test --quiet \
    --manifest-path "$relocated_workspace/Cargo.toml" \
    --target-dir "$relocated_target" \
    -p consumer \
    >/dev/null 2>&1
then
    echo "FAIL: copied path-fixtures artifact unexpectedly relocated itself" >&2
    exit 1
fi

warm_before="$(
    find "$relocated_target/debug" \
        -type f \( -name 'libwarm_cache-*.rlib' -o -name 'libwarm_cache.rlib' \) -print -quit
)"
if [[ -z "$warm_before" ]]; then
    echo "FAIL: warm-cache artifact missing before targeted invalidation" >&2
    exit 1
fi

fakebin="${scratch}/fakebin"
mkdir -p "$fakebin"
cat >"$fakebin/cargo" <<'EOF'
#!/usr/bin/env bash
exit 71
EOF
chmod +x "$fakebin/cargo"

if PATH="$fakebin:$PATH" "$invalidate" \
    "$relocated_workspace/Cargo.toml" \
    "$relocated_target" \
    "$pending_marker" \
    path-fixtures
then
    echo "FAIL: injected invalidation failure unexpectedly succeeded" >&2
    exit 1
fi
if [[ ! -f "$pending_marker" ]]; then
    echo "FAIL: failed invalidation cleared the durable pending marker" >&2
    exit 1
fi

# Model the next reset: it sees the marker on an already-populated target and
# retries cleanup instead of accepting that target as warm.
"$invalidate" \
    "$relocated_workspace/Cargo.toml" \
    "$relocated_target" \
    "$pending_marker" \
    path-fixtures

if [[ -e "$pending_marker" ]]; then
    echo "FAIL: successful retry retained the pending marker" >&2
    exit 1
fi
if [[ ! -f "$warm_before" ]]; then
    echo "FAIL: targeted invalidation removed an unrelated warm artifact" >&2
    exit 1
fi

# The normal populated-target reset path has no marker and must remain a
# zero-Cargo no-op. Keep the failing fake cargo first in PATH to prove it.
PATH="$fakebin:$PATH" "$invalidate" \
    "$relocated_workspace/Cargo.toml" \
    "$relocated_target" \
    "$pending_marker" \
    path-fixtures

cargo test --quiet \
    --manifest-path "$relocated_workspace/Cargo.toml" \
    --target-dir "$relocated_target" \
    -p consumer \
    >/dev/null

echo "agent-pool relocated Cargo cache: regression passed"
