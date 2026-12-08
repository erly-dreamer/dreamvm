// &sol; (solidus) in a static href decoding to protocol-relative //evil.com is rejected.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct SolXss {
    pub label: String,
}

fn template() -> &'static Template<SolXss> {
    heex!(SolXss, r#"<a href="/&sol;evil.com">{@label}</a>"#)
}

fn main() {}
