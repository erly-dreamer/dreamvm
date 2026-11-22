// Minimal Result(a, b) type definition and higher-order `map` function
// for fixture generation.
//
// Sourced from gleam-lang/gleam_stdlib (Apache-2.0).
// The original definition is at:
//   https://github.com/gleam-lang/stdlib/blob/main/src/gleam/result.gleam
//
// The package name in the resulting .cache file reflects the xtask's
// synthetic project name (erly_fixture_result), not gleam_stdlib. The
// fixture file retains the gleam_stdlib_ prefix to convey intent.

pub type Result(a, b) {
  Ok(a)
  Error(b)
}

pub fn map(over result: Result(a, e), with fun: fn(a) -> b) -> Result(b, e) {
  case result {
    Ok(x) -> Ok(fun(x))
    Error(e) -> Error(e)
  }
}
