// The `streams` field name is reserved by Phoenix LiveView.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct HasStreams {
    pub streams: Vec<String>,
}

fn main() {}
