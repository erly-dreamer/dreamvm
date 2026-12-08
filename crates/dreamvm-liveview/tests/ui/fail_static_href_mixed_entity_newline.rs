// /a&b&#10;c contains a decoded newline control character.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct MixedXss {
    pub label: String,
}

fn template() -> &'static Template<MixedXss> {
    heex!(MixedXss, r#"<a href="/a&amp;b&#10;c">{@label}</a>"#)
}

fn main() {}
