#!/usr/bin/env bash
# Synthetic tests for check-worktree-cargo-target.sh. No live worktree or
# Cargo configuration is modified.

set -euo pipefail

# Scenarios set TMPDIR and target overrides explicitly where they matter.
unset TMPDIR CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guard="${script_dir}/check-worktree-cargo-target.sh"
scratch="$(mktemp -d "${HOME}/dream-target-guard-test.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

home="${scratch}/home"
pool="${scratch}/repo/.claude/agent-pool"
slot="${pool}/slot-3"
mkdir -p "$home" "$slot/.cargo"

# write_config <target-dir> [<TMPDIR value as TOML>]
write_config() {
    local target="$1"
    local tmpdir="${2:-\"${home}/dream-slot-3-disk/tmp\"}"
    cat >"$slot/.cargo/config.toml" <<EOF
[alias]
xtask = "run --quiet -p xtask --"

[build]
target-dir = "$target"

[env]
TMPDIR = $tmpdir
EOF
}

expect_ok() {
    local label="$1"
    shift
    if ! output="$("$@" 2>&1)"; then
        echo "FAIL: ${label}: expected success" >&2
        echo "$output" >&2
        exit 1
    fi
}

expect_fail() {
    local label="$1"
    local needle="$2"
    shift 2
    if output="$("$@" 2>&1)"; then
        echo "FAIL: ${label}: expected failure" >&2
        exit 1
    fi
    if [[ "$output" != *"$needle"* || "$output" != *"repair: bash scripts/init-worktree-cargo.sh"* ]]; then
        echo "FAIL: ${label}: wrong diagnostic" >&2
        echo "$output" >&2
        exit 1
    fi
}

# Main and ordinary non-pool worktrees remain unrestricted.
expect_ok "ordinary checkout" env HOME="$home" "$guard" "${scratch}/repo"

expected="${home}/dream-slot-3-disk"
mkdir -p "$expected/tmp"
write_config "$expected"
expect_ok "canonical pool target" env HOME="$home" "$guard" "$slot"

# Cargo's table form of an env setting names the directory under `value`.
write_config "$expected" "{ value = \"${expected}/tmp\", force = true }"
expect_ok "forced TMPDIR table form" env HOME="$home" "$guard" "$slot"

expect_ok "forced TMPDIR beats an inherited value" env HOME="$home" TMPDIR=/tmp "$guard" "$slot"

wrong_tmp="${home}/elsewhere/tmp"
write_config "$expected" "{ value = \"${wrong_tmp}\", force = true }"
expect_fail "wrong forced TMPDIR" "sets TMPDIR to ${wrong_tmp}" env HOME="$home" "$guard" "$slot"

# A legacy plain setting does not override an inherited TMPDIR.
write_config "$expected"
expect_fail "inherited TMPDIR" "inherited TMPDIR /tmp" env HOME="$home" TMPDIR=/tmp "$guard" "$slot"
expect_ok "inherited TMPDIR matching the slot" env HOME="$home" TMPDIR="${expected}/tmp" "$guard" "$slot"

rm "$slot/.cargo/config.toml"
expect_fail "missing target-dir" "no [build] target-dir" env HOME="$home" "$guard" "$slot"

write_config "$expected"
rmdir "$expected/tmp" "$expected"
expect_fail "missing target directory" "target directory does not exist" \
    env HOME="$home" "$guard" "$slot"
mkdir -p "$expected/tmp"

inside="$slot/target"
mkdir -p "$inside"
write_config "$inside"
expect_fail "in-worktree target" "target is inside the worktree" env HOME="$home" "$guard" "$slot"

wrong="${home}/some-other-target"
mkdir -p "$wrong"
write_config "$wrong"
expect_fail "wrong external target" "resolves to ${wrong}" env HOME="$home" "$guard" "$slot"

write_config "$expected"
expect_fail "environment override" "CARGO_TARGET_DIR resolves to ${wrong}" \
    env HOME="$home" CARGO_TARGET_DIR="$wrong" "$guard" "$slot"

write_config "$expected"
expect_fail "CARGO_BUILD_TARGET_DIR override" "CARGO_BUILD_TARGET_DIR resolves to ${wrong}" \
    env HOME="$home" CARGO_BUILD_TARGET_DIR="$wrong" "$guard" "$slot"

# The temporary directory prerequisites hold independently of target selection.
write_config "$expected"
rmdir "$expected/tmp"
expect_fail "missing TMPDIR directory" "${expected}/tmp" env HOME="$home" "$guard" "$slot"
mkdir -p "$expected/tmp"
printf '[alias]\nxtask = "x"\n\n[build]\ntarget-dir = "%s"\n' "$expected" >"$slot/.cargo/config.toml"
expect_fail "missing TMPDIR setting" "no [env] TMPDIR" env HOME="$home" "$guard" "$slot"
write_config "$expected"

# Inject a fake stat command so the tmpfs case is deterministic on hosts whose
# /tmp is not RAM-backed.
fakebin="${scratch}/fakebin"
mkdir -p "$fakebin"
cat >"$fakebin/stat" <<'EOF'
#!/usr/bin/env bash
echo tmpfs
EOF
chmod +x "$fakebin/stat"
expect_fail "RAM-backed target" "target is on RAM-backed tmpfs" \
    env HOME="$home" PATH="$fakebin:$PATH" "$guard" "$slot"

echo "worktree Cargo target guard: all scenarios passed"
