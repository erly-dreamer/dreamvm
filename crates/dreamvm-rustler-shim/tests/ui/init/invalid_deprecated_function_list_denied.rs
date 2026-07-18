#![deny(deprecated)]

fn first() {}

rustler::init!("Elixir.Init.DeprecatedList", [first]);

fn main() {}
