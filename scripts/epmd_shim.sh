#!/bin/sh
# epmd_shim.sh -- pass through to an external epmd binary.
#
# DREAM's install layout places this script at $ROOTDIR/bin/epmd so that
# OTP boot scripts and tools that call `epmd` directly (e.g. `epmd -names`,
# `epmd -port 4369`) can use an externally installed daemon. DREAM nodes may
# instead use the embedded EPMD selected by their node configuration.
#
# The system epmd is resolved at runtime via $PATH or the well-known
# OTP install path. If neither is found the script exits 1 with a
# diagnostic on stderr so the failure is visible rather than silent.

# Prefer $ERL_EPMD_PATH (OTP convention for overriding the epmd binary).
if [ -n "$ERL_EPMD_PATH" ] && [ -x "$ERL_EPMD_PATH" ]; then
    exec "$ERL_EPMD_PATH" "$@"
fi

# Try PATH first, but do not resolve this shim back to itself when its install
# directory is at the front of PATH.
if command -v epmd >/dev/null 2>&1; then
    CANDIDATE=$(command -v epmd)
    SELF=$(readlink -f "$0" 2>/dev/null || printf '%s\n' "$0")
    RESOLVED=$(readlink -f "$CANDIDATE" 2>/dev/null || printf '%s\n' "$CANDIDATE")
    if [ "$RESOLVED" != "$SELF" ]; then
        exec "$CANDIDATE" "$@"
    fi
fi

# Fallback: well-known mise per-user install path.  We look for the most
# recently installed erlang version under ~/.local/share/mise/installs/erlang/
# to avoid hard-coding a specific OTP version here.
MISE_ERLANG_BASE="${HOME}/.local/share/mise/installs/erlang"
if [ -d "$MISE_ERLANG_BASE" ]; then
    # Sort versions numerically descending; pick the first that has epmd.
    BEST_EPMD=$(find "$MISE_ERLANG_BASE" -maxdepth 3 -name epmd -type f 2>/dev/null \
        | sort -t/ -k8 -rV 2>/dev/null | head -1)
    if [ -n "$BEST_EPMD" ] && [ -x "$BEST_EPMD" ]; then
        exec "$BEST_EPMD" "$@"
    fi
fi

echo "epmd: no external epmd found; install OTP or set ERL_EPMD_PATH" >&2
exit 1
