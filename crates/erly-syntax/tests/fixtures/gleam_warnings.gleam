//// A module written to make the compiler complain, so the cache carries a
//// representative spread of `Warning` variants.

pub type Colour {
  Red
  Green
}

@deprecated("Use `green` instead")
pub const red: Colour = Red

pub fn unfinished() -> Int {
  todo
}

pub fn double_negation(x: Int) -> Int {
  - -x
}

pub fn shadowed(unused_result: Result(Int, Nil)) -> Colour {
  let unused = 1
  case unused_result {
    Ok(_) -> Red
    Error(_) -> Green
    Ok(_) -> Red
  }
}

pub fn uses_deprecated() -> Colour {
  red
}
