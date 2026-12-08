// The `live_action` field name is reserved by Phoenix.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct HasLiveAction {
    pub live_action: String,
}

fn main() {}
