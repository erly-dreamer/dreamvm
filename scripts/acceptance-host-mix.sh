#!/bin/sh

# BEAM producers normally receive DREAM's compatibility commands at the front
# of PATH so nested language tools return through the assembling executable.
# These acceptance profiles qualify the assembled artifact with the pinned
# reference compiler. Remove that one private prefix and use the host Mix
# and Erlang runtime selected by the repository toolchain.
set -eu

case ${PATH-} in
  *:*) PATH=${PATH#*:} ;;
  *)
    echo "host Mix compiler expected DREAM's private PATH prefix" >&2
    exit 1
    ;;
esac

: "${ERL_FLAGS:=+S 4:4}"
export ERL_FLAGS PATH

exec mix "$@"
