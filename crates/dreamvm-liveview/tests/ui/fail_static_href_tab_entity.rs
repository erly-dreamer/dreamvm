// &Tab; decodes to a control character rejected in URLs.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct TabXss {
    pub label: String,
}

fn template() -> &'static Template<TabXss> {
    heex!(TabXss, r#"<a href="/path?a&Tab;b">{@label}</a>"#)
}

fn main() {}
