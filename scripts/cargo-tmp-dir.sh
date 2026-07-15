#!/usr/bin/env bash
# Print the on-disk temporary directory used by DREAM's build and test recipes.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
target_dir="$(bash "${script_dir}/cargo-target-dir.sh")"
tmp_dir="${target_dir}/tmp"

mkdir -p "${tmp_dir}"

fstype="$(stat -f -c %T "${tmp_dir}")"
case "${fstype}" in
    tmpfs|ramfs)
        echo "error: DREAM's temporary directory ${tmp_dir} is on ${fstype}." >&2
        echo "Build and test temp files must use an on-disk Cargo target." >&2
        exit 1
        ;;
esac

printf '%s\n' "${tmp_dir}"
