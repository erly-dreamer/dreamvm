// &nbsp; decodes to U+00A0 non-breaking space rejected in URLs.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct NbspXss {
    pub label: String,
}

fn template() -> &'static Template<NbspXss> {
    heex!(NbspXss, r#"<a href="/path?a&nbsp;b">{@label}</a>"#)
}

fn main() {}
