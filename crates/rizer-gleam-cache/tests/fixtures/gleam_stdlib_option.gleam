// Minimal Option(a) type definition for fixture generation.
//
// Sourced from gleam-lang/gleam_stdlib (Apache-2.0).
// The original definition is at:
//   https://github.com/gleam-lang/stdlib/blob/main/src/gleam/option.gleam
//
// Vendored verbatim (two-constructor form). The package name in the
// resulting .cache file reflects the xtask's synthetic project name
// (rizer_fixture_option), not gleam_stdlib. The fixture file retains
// the gleam_stdlib_ prefix to convey intent.

pub type Option(a) {
  Some(a)
  None
}
