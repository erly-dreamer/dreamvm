#!/usr/bin/env bash
# Fail before compilation when an agent-pool slot has lost its Cargo target
# isolation. Ordinary main checkouts and non-pool worktrees are intentionally
# outside this guard.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(realpath -m "${1:-${script_dir}/..}")"

if [[ ! "$repo_root" =~ ^(.+)/\.claude/agent-pool/(slot-([1-9][0-9]*))$ ]]; then
    exit 0
fi

slot_name="${BASH_REMATCH[2]}"
expected="${HOME}/dream-${slot_name}-disk"
config="${repo_root}/.cargo/config.toml"

fail() {
    echo "error: agent-pool Cargo target isolation is invalid: $1" >&2
    echo "expected: ${expected}" >&2
    echo "repair: bash scripts/init-worktree-cargo.sh" >&2
    exit 1
}

if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
    configured="$CARGO_TARGET_DIR"
    source_name="CARGO_TARGET_DIR"
elif [[ -n "${CARGO_BUILD_TARGET_DIR:-}" ]]; then
    # Cargo resolves `build.target-dir` from this env mapping too, and both
    # env overrides beat the config file, so guard the same chain Cargo uses.
    configured="$CARGO_BUILD_TARGET_DIR"
    source_name="CARGO_BUILD_TARGET_DIR"
elif [[ -f "$config" ]]; then
    configured="$(awk '
        /^[[:space:]]*\[build\][[:space:]]*$/ { in_build = 1; next }
        /^[[:space:]]*\[/ { in_build = 0 }
        in_build && /^[[:space:]]*target-dir[[:space:]]*=/ {
            value = $0
            sub(/^[^=]*=[[:space:]]*/, "", value)
            sub(/[[:space:]]*#.*/, "", value)
            gsub(/^[[:space:]"\047]+|[[:space:]"\047]+$/, "", value)
            print value
            exit
        }
    ' "$config")"
    source_name="$config"
else
    configured=""
    source_name="$config"
fi

[[ -n "$configured" ]] || fail "no [build] target-dir in ${source_name}"

if [[ "$configured" != /* ]]; then
    configured="${repo_root}/${configured}"
fi
actual="$(realpath -m "$configured")"
expected_real="$(realpath -m "$expected")"

[[ -d "$actual" ]] || fail "target directory does not exist: ${actual}"

case "$actual/" in
    "$repo_root/"*) fail "target is inside the worktree: ${actual}" ;;
esac

fstype="$(stat -f -c %T "$actual")"
case "$fstype" in
    tmpfs|ramfs)
        fail "target is on RAM-backed ${fstype}: ${actual}"
        ;;
esac

[[ "$actual" == "$expected_real" ]] || fail "${source_name} resolves to ${actual}"

expected_tmp="${expected_real}/tmp"
configured_tmp="$(awk '
    /^[[:space:]]*\[env\][[:space:]]*$/ { in_env = 1; next }
    /^[[:space:]]*\[/ { in_env = 0 }
    in_env && /^[[:space:]]*TMPDIR[[:space:]]*=/ {
        value = $0
        sub(/^[^=]*=[[:space:]]*/, "", value)
        sub(/[[:space:]]*#.*/, "", value)
        # Accept both `TMPDIR = "dir"` and `TMPDIR = { value = "dir", force = true }`.
        if (value ~ /^\{/) {
            if (!match(value, /value[[:space:]]*=[[:space:]]*"[^"]*"/)) exit
            value = substr(value, RSTART, RLENGTH)
            sub(/^[^=]*=[[:space:]]*/, "", value)
        }
        gsub(/^[[:space:]"\047]+|[[:space:]"\047]+$/, "", value)
        print value
        exit
    }
' "$config")"

[[ -n "$configured_tmp" ]] || fail "no [env] TMPDIR in ${config}"
actual_tmp="$(realpath -m "$configured_tmp")"
[[ "$actual_tmp" == "$expected_tmp" ]] || fail "${config} sets TMPDIR to ${actual_tmp}"
[[ -d "$actual_tmp" ]] || fail "temporary directory does not exist: ${actual_tmp}"

tmp_fstype="$(stat -f -c %T "$actual_tmp")"
case "$tmp_fstype" in
    tmpfs|ramfs)
        fail "temporary directory is on RAM-backed ${tmp_fstype}: ${actual_tmp}"
        ;;
esac
