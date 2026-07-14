#!/bin/sh

# BEAM producers normally receive DREAM's compatibility commands at the front
# of PATH so nested language tools return through the assembling executable.
# Tokenboard deliberately measures the assembled artifact rather than Phoenix
# compiler performance, so remove that one private prefix and use the
# mise-pinned host Mix and Erlang runtime for this large clean build.
set -eu

case ${PATH-} in
  *:*) PATH=${PATH#*:} ;;
  *)
    echo "Tokenboard's host Mix wrapper expected DREAM's private PATH prefix" >&2
    exit 1
    ;;
esac

: "${ERL_FLAGS:=+S 4:4}"
export ERL_FLAGS PATH

exec mix "$@"
