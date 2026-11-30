#!/bin/sh
# epmd_shim.sh -- pass through to an external epmd binary.
#
# DREAM's install layout places this script at $ROOTDIR/bin/epmd so that
# OTP boot scripts and tools that call `epmd` directly (e.g. `epmd -names`,
# `epmd -port 4369`) can use an externally installed daemon. DREAM nodes may
# instead use the embedded EPMD selected by their node configuration.
#
# The system epmd is resolved at runtime via $ERL_EPMD_PATH, $PATH or the
# well-known OTP install path; the shim never selects itself. If nothing
# usable is found the script exits 1 with a diagnostic on stderr so the
# failure is visible rather than silent.

SELF=$(readlink -f "$0" 2>/dev/null || printf '%s\n' "$0")

# Succeeds when $1 is an executable file other than this shim.
usable() {
    [ -f "$1" ] && [ -x "$1" ] || return 1
    resolved=$(readlink -f "$1" 2>/dev/null || printf '%s\n' "$1")
    [ "$resolved" != "$SELF" ]
}

# Prefer $ERL_EPMD_PATH (OTP convention for overriding the epmd binary).
if [ -n "$ERL_EPMD_PATH" ]; then
    # A bare name would be searched on PATH by exec, not the file checked.
    case $ERL_EPMD_PATH in
        */*) override=$ERL_EPMD_PATH ;;
        *) override=./$ERL_EPMD_PATH ;;
    esac
    if usable "$override"; then
        exec "$override" "$@"
    fi
fi

# Try every PATH entry, skipping this shim when its install directory is at
# the front of PATH.
OLD_IFS=$IFS
IFS=:
for dir in $PATH; do
    candidate="${dir:-.}/epmd"
    if usable "$candidate"; then
        IFS=$OLD_IFS
        exec "$candidate" "$@"
    fi
done
IFS=$OLD_IFS

# Fallback: well-known mise per-user install path.  We look for the newest
# erlang version under $HOME/.local/share/mise/installs/erlang/ that has a
# usable epmd, to avoid hard-coding a specific OTP version here.
MISE_ERLANG_BASE="${HOME}/.local/share/mise/installs/erlang"
if [ -d "$MISE_ERLANG_BASE" ]; then
    # Sort versions descending; take the first candidate that is usable.
    # One path per line, so a HOME containing spaces survives.
    while IFS= read -r candidate; do
        if usable "$candidate"; then
            exec "$candidate" "$@"
        fi
    done <<EOF
$(find "$MISE_ERLANG_BASE" -maxdepth 3 -name epmd -type f 2>/dev/null | sort -rV 2>/dev/null)
EOF
fi

echo "epmd: no external epmd found; install OTP or set ERL_EPMD_PATH" >&2
exit 1
