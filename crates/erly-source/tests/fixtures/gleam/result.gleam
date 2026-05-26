// result.gleam -- uses Result with explicit pattern match.
pub fn divide(a: Int, b: Int) -> Result(Int, String) {
  case b {
    0 -> Error("division by zero")
    _ -> Ok(a / b)
  }
}

pub fn safe_sqrt(n: Float) -> Result(Float, String) {
  case n <. 0.0 {
    True -> Error("negative input")
    False -> Ok(n)
  }
}
