// Entity-decoded javascript: scheme in a static href is rejected.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct Xss {
    pub label: String,
}

fn template() -> &'static Template<Xss> {
    heex!(Xss, r#"<a href="&#106;avascript:alert(1)">{@label}</a>"#)
}

fn main() {}
