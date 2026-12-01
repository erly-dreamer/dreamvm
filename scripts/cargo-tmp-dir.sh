#!/usr/bin/env bash
# Print the on-disk temporary directory used by DREAM's build and test recipes.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Reject a misconfigured agent-pool Cargo target before anything is resolved
# or created, so a wrong target never gains a tmp/ directory.
bash "${script_dir}/check-worktree-cargo-target.sh"

target_dir="$(bash "${script_dir}/cargo-target-dir.sh")"
tmp_dir="${target_dir}/tmp"

# Judge the filesystem before creating anything beneath it, so a RAM-backed
# target fails here without leaving a tmp directory behind. A fresh checkout
# has no target/ yet; probe the nearest existing ancestor, which is where
# Cargo will materialize the target and whose filesystem it inherits.
probe_dir="${target_dir}"
while [[ ! -d "${probe_dir}" ]]; do
    parent="$(dirname "${probe_dir}")"
    [[ "${parent}" == "${probe_dir}" ]] && break
    probe_dir="${parent}"
done
fstype="$(stat -f -c %T "${probe_dir}")"
case "${fstype}" in
    tmpfs|ramfs)
        echo "error: DREAM's Cargo target ${target_dir} is on ${fstype}." >&2
        echo "Build and test temp files must use an on-disk Cargo target." >&2
        exit 1
        ;;
esac

mkdir -p "${tmp_dir}"
if [[ ! -e "${target_dir}/CACHEDIR.TAG" ]]; then
    printf 'Signature: 8a477f597d28d172789f06886806bc55\n# This file is a cache directory tag created by cargo.\n' \
        >"${target_dir}/CACHEDIR.TAG"
fi

printf '%s\n' "${tmp_dir}"
