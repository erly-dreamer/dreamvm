// The `flash` field name is reserved by Phoenix.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct HasFlash {
    pub flash: String,
}

fn main() {}
