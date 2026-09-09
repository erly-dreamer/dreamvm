//! Source guard for exact selected `ProcessHandle` lifecycle-wait terminals.

const NODE_SOURCE: &str = include_str!("../../dreamvm-host-runtime/src/node.rs");

fn function_slice<'source>(
    source: &'source str,
    signature: &str,
    next_rustdoc: &str,
) -> &'source str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("missing {signature}"));
    let end = source[start..]
        .find(next_rustdoc)
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing end marker for {signature}"));
    &source[start..end]
}

fn assert_exact_selected_wait_terminal(function: &str) {
    let function = function
        .lines()
        .map(str::trim_start)
        .collect::<Vec<_>>()
        .join("\n");
    let selected_reason = concat!(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n",
        "Ok(Err(reason)) => {\n",
        "cancellation.disarm();\n",
        "Ok(reason)\n",
        "}",
    );
    let selected_completion = concat!(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n",
        "Ok(Ok(completion)) => {\n",
        "cancellation.disarm();\n",
        "Err(WaitError::UnexpectedCompletion(completion))\n",
        "}",
    );

    assert!(function.contains(selected_reason));
    assert!(function.contains(selected_completion));
    assert_eq!(function.matches("Ok(reason)").count(), 1);
    assert_eq!(
        function
            .matches("WaitError::UnexpectedCompletion(completion)")
            .count(),
        1,
    );
    assert!(!function.contains("reason.clone()"));
    assert!(!function.contains("completion.clone()"));
}

#[test]
fn selected_wait_channels_carry_exact_owned_outcomes() {
    assert!(NODE_SOURCE.contains(concat!(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n",
        "type MonitoredCompletion = Result<OwnedTerm, OwnedTerm>;",
    )));
    assert_eq!(
        NODE_SOURCE
            .matches("CompletionSender::new_monitored_owned")
            .count(),
        2
    );
}

#[test]
fn every_selected_wait_terminal_moves_its_exact_owner() {
    let wait = function_slice(
        NODE_SOURCE,
        "pub async fn wait(&self)",
        "    /// Wait for this process to exit, bounded by one async deadline.",
    );
    let wait_blocking = function_slice(
        NODE_SOURCE,
        "pub fn wait_blocking(&self)",
        "    /// Wait for this process to exit, bounded by one blocking deadline.",
    );
    let wait_timeout_blocking = function_slice(
        NODE_SOURCE,
        "pub fn wait_timeout_blocking(&self",
        "    /// Call this process and decode its typed reply within `timeout`.",
    );

    for function in [wait, wait_blocking, wait_timeout_blocking] {
        assert_exact_selected_wait_terminal(function);
    }
}
