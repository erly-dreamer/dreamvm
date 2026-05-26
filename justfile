# DREAM task runner
#
# `just gate`      -- fast pre-commit check. Covers the gates that
#                     have actually failed post-commit: fmt-check,
#                     clippy `-D warnings`, and the layer rule.
#                     Run before every commit.
# `just preflight` -- full local CI sweep. Covers fmt, build, clippy,
#                     test, check-layers. Run before push or when in
#                     doubt. Delegates to `cargo xtask preflight`.
# `just check-layers` -- layer rule only.
# `just fmt`       -- format the workspace.
# `just fmt-check` -- fmt-check only (subset of `just gate`).
# `just lint`      -- clippy `-D warnings` only (subset of `just gate`).

# Default recipe -- list recipes when `just` is invoked with no args.
default:
    @just --list

# Fast pre-commit gate: fmt-check + clippy + check-layers.
gate:
    cargo fmt --check --all
    cargo clippy --workspace --all-targets -- -D warnings
    cargo xtask check-layers

# Full local CI sweep: fmt-check, build, clippy, test, check-layers.
preflight:
    cargo xtask preflight

# Layer rule only.
check-layers:
    cargo xtask check-layers

# Format the workspace.
fmt:
    cargo fmt --all

# Fmt-check only.
fmt-check:
    cargo fmt --check --all

# Clippy `-D warnings` only.
lint:
    cargo clippy --workspace --all-targets -- -D warnings

# Run the full test suite.
test:
    cargo test --workspace
