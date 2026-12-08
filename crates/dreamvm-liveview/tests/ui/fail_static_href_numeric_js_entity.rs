// &#106;avascript: decodes to javascript: scheme.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct NumJsXss {
    pub label: String,
}

fn template() -> &'static Template<NumJsXss> {
    heex!(NumJsXss, r#"<a href="&#106;avascript:alert(1)">{@label}</a>"#)
}

fn main() {}
