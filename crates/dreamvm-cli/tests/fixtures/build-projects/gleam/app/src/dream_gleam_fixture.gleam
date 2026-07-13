import dream_gleam_dep

@external(erlang, "dream_gleam_priv", "read")
fn read_priv() -> BitArray

pub fn answer() {
  dream_gleam_dep.answer()
}

pub fn probe() {
  #(answer(), read_priv())
}
