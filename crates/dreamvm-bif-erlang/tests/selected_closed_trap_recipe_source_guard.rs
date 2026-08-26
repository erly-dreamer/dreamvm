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

#[test]
fn os_cmd_uses_cancellable_host_work_and_explicit_death_shape() {
    let source = include_str!("../src/stdlib.rs");

    for required in [
        "trap_blocking_resume_with(",
        "run_cmd_blocking(\n                    &script,",
        "&cancel,",
        "struct CmdResumeRecipe {\n    run: CmdRun,",
        "run: CmdRun::Badarg",
        "return raise_cmd_badarg(context)",
        "context.raise_term(Class::Error",
        "build_cmd_charlist(builder, &bytes)?",
    ] {
        assert!(
            source.contains(required),
            "missing os:cmd trap law: {required}"
        );
    }

    assert!(source.contains("CmdReadEnd::Cancelled"));
    assert!(source.contains("return CmdRun::Cancelled"));
    assert!(!source.contains("struct CmdResumeRecipe {\n    run: Term"));
}
