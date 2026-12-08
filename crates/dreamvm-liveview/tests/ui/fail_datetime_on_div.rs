// Dynamic datetime is only supported on <time> elements.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct BadDatetime {
    pub ts: String,
}

fn template() -> &'static Template<BadDatetime> {
    heex!(BadDatetime, r#"<div datetime={@ts}>content</div>"#)
}

fn main() {}
