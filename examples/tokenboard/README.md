# Tokenboard

The Tokenboard Rust services and Rust LiveView companion were retired during
the C1 runtime-authority cutover. They used the owning-term BIF and
BEAM-started native-process interfaces that C1 replaces. Git history retains
their source and tests for the later C5 Rust interop redesign.

The [Phoenix application](../../acceptance/phoenix_app/) remains in the
workspace. Its Rust integration and assembled executable need a new selected
runtime interface before those acceptance scenarios can run again.
