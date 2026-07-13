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
