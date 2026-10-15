import dream_gleam_dep
import gleam/list
import gleam/string

@external(erlang, "dream_gleam_priv", "read")
fn read_priv() -> BitArray

pub fn answer() {
  dream_gleam_dep.answer()
}

pub fn probe() {
  #(answer(), read_priv())
}

// Exercise generated stdlib modules and their Erlang Unicode/string FFI.
pub fn stdlib_probe() {
  let numbers =
    [1, 2, 3, 4]
    |> list.map(fn(value) { value * 2 })
    |> list.filter(fn(value) { value > 4 })
    |> list.reverse
  #(
    numbers,
    string.uppercase("h\u{e9}ll\u{f6}"),
    string.split("one::two", "::"),
    string.length("e\u{301}"),
  )
}
