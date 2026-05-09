// option.gleam -- custom Option-like type.
pub type Maybe(a) {
  Some(a)
  None
}

pub fn map(opt: Maybe(a), f: fn(a) -> b) -> Maybe(b) {
  case opt {
    Some(x) -> Some(f(x))
    None -> None
  }
}
