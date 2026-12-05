// result.gleam -- uses Result with explicit pattern match.
pub fn divide(a: Int, b: Int) -> Result(Int, String) {
  case b {
    0 -> Error("division by zero")
    _ -> Ok(a / b)
  }
}

// Checks the input is non-negative and echoes it back; parser tests only
// exercise the Result/case syntax, not the arithmetic.
pub fn check_non_negative(n: Float) -> Result(Float, String) {
  case n <. 0.0 {
    True -> Error("negative input")
    False -> Ok(n)
  }
}
