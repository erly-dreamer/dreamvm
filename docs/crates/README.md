# Crate scope documents

This directory is maintainer-facing. Each page records a crate's ownership,
layer, scope boundaries, performance budget, test strategy, and design
evidence. Developers learning a public Rust API should begin with that crate's
rustdoc and the [public guides](../guides/README.md).

[`dreamvm-boot-image`](dreamvm-boot-image.md) is an implemented internal
artifact envelope without a runtime or CLI consumer. It is not a currently
usable runtime capability.
