# `erly-symbols`

**Layer:** 0 (identity foundation)

## Purpose and ownership

`erly-symbols` owns the canonical BEAM identity vocabulary shared across offline tools, wire codecs, and the DREAM runtime: `Atom`, `Pid`, `Port`, `Ref`, `NodeName`, `Mfa`, `Fun`, `TypeRef`, and `ModuleRef`, together with representation-neutral OTP `phash` and `phash2` hashing. Per [ADR 0004](../decisions/0004-identity-types-live-once.md), DREAM wraps these identities inside `dreamvm-core-word` for 64-bit word packing and never forks them.

## Boundaries

- **In scope:** UTF-8 and Latin-1 atom validation (`<= 255` codepoints), inline small-atom storage, cross-node `(serial, number, node)` `Pid` ordering, `Ref`/`Port` Creation-4 layouts, OTP atom quoting, Gleam module-name demangling, and deterministic `phash`/`phash2` state machines.
- **Out of scope:** VM-local atom tables (`dreamvm-core-word`), heap allocation (`dreamvm-core-heap`), and binary wire framing (`erly-etf`).

## Testing

Differential tests verify atom quoting, identity ordering, and `phash`/`phash2` digests against the `mise.toml`-pinned OTP.
