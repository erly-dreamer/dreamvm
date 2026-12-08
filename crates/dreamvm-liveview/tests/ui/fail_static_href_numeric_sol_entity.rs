// &#47 (semicolon-less numeric solidus) in a static href decoding to protocol-relative //evil.com is rejected.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct NumSolXss {
    pub label: String,
}

fn template() -> &'static Template<NumSolXss> {
    heex!(NumSolXss, r#"<a href="/&#47evil.com">{@label}</a>"#)
}

fn main() {}
