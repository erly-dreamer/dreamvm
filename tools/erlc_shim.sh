#!/bin/sh
# tools/erlc_shim.sh -- diagnostic wrapper for the DREAM install's erlc entry.
#
# DREAM does not bundle its own Erlang compiler.  `bin/erlc` in the install
# tree is a symlink to the system `erlc` produced by `cargo xtask install`.
# That symlink requires OTP to be installed alongside DREAM (e.g. via
# `mise install erlang@29.0.1`).
#
# This script is an opt-in replacement for that symlink in the unusual case
# where the symlink target is missing (e.g. OTP not yet installed, or PATH
# not set up before `cargo xtask install` ran).  It resolves `erlc` from
# several candidate locations in priority order and produces a clear
# diagnostic when none is found.
#
# Usage: place this script at $DREAM_INSTALL/bin/erlc (replacing the symlink)
#   or call it directly: tools/erlc_shim.sh [erlc-args...]
#
# Decision: SHIM system erlc for v0.6.
#   Pro: cheap, OTP-faithful, mise layout already has erlc symlinked.
#   Con: requires OTP installed alongside DREAM.
#   Verdict: SHIM.  Bundling the OTP compiler is a v0.7 concern; v0.6 is
#     "DREAM as a BEAM-compatible runtime", not a compiler distribution.
#   See docs/guides/install.md for the erlc and epmd stance.

set -eu

# 1. $ERL_COMPILER_PATH -- explicit override for non-standard setups.
if [ -n "${ERL_COMPILER_PATH:-}" ] && [ -x "${ERL_COMPILER_PATH}" ]; then
    exec "${ERL_COMPILER_PATH}" "$@"
fi

# 2. PATH lookup -- covers mise / asdf / kerl / system OTP installs.
if command -v erlc >/dev/null 2>&1; then
    exec erlc "$@"
fi

# 3. Mise erlang install tree fallback.  Prefer the highest OTP version
#    present under ~/.local/share/mise/installs/erlang/.
MISE_ERLANG_BASE="${HOME}/.local/share/mise/installs/erlang"
if [ -d "${MISE_ERLANG_BASE}" ]; then
    BEST_ERLC=$(find "${MISE_ERLANG_BASE}" -maxdepth 3 -name erlc -type f 2>/dev/null \
        | sort -t/ -k8 -rV 2>/dev/null | head -1)
    if [ -n "${BEST_ERLC}" ] && [ -x "${BEST_ERLC}" ]; then
        exec "${BEST_ERLC}" "$@"
    fi
fi

# 4. asdf erlang install tree fallback.
ASDF_ERLANG_BASE="${ASDF_DATA_DIR:-${HOME}/.asdf}/installs/erlang"
if [ -d "${ASDF_ERLANG_BASE}" ]; then
    BEST_ERLC=$(find "${ASDF_ERLANG_BASE}" -maxdepth 3 -name erlc -type f 2>/dev/null \
        | sort -t/ -k8 -rV 2>/dev/null | head -1)
    if [ -n "${BEST_ERLC}" ] && [ -x "${BEST_ERLC}" ]; then
        exec "${BEST_ERLC}" "$@"
    fi
fi

# 5. Not found -- print a helpful diagnostic and exit 1.
cat >&2 <<'EOF'
erlc_shim: cannot locate erlc.  DREAM does not bundle the Erlang compiler;
it uses the system erlc from an OTP installation.

To fix this, install OTP alongside DREAM:

  mise install erlang@29.0.1   # recommended: the DREAM reference OTP version
  # then re-install or re-run cargo xtask install to recreate the bin/erlc symlink

Or set ERL_COMPILER_PATH to the full path of the erlc binary you want to use:

  export ERL_COMPILER_PATH=/path/to/otp/bin/erlc
EOF
exit 1
