//! Selected closed trap-recipe ownership and failure guard.

#[test]
fn lifecycle_traps_carry_closed_host_replies_into_destination_recipes() {
    let source = include_str!("../src/lifecycle.rs");

    for required in [
        "trap_future_resume_with(",
        "struct NetTicktimeResumeRecipe {\n    reply: NetTicktimeReply,\n}",
        "reply: NetTicktimeReply::SystemLimit",
        "context.raise_term(Class::Error",
        "struct ConnectNodeResumeRecipe {\n    connected: bool,\n}",
        "Box::new(ConnectNodeResumeRecipe { connected: false })",
    ] {
        assert!(
            source.contains(required),
            "missing lifecycle trap law: {required}"
        );
    }

    assert!(!source.contains("struct NetTicktimeResumeRecipe {\n    reply: Term"));
    assert!(!source.contains("struct ConnectNodeResumeRecipe {\n    connected: Term"));
}
