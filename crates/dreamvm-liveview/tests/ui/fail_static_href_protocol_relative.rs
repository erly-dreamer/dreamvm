// Protocol-relative href is rejected.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct Evil {
    pub label: String,
}

fn template() -> &'static Template<Evil> {
    heex!(Evil, r#"<a href="//evil.com">{@label}</a>"#)
}

fn main() {}
