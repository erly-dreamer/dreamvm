//! Source guards for exact selected off-VM monitored completion terminals.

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
        3
    );
}

#[test]
fn selected_blocking_multi_call_indexes_exact_owned_completions() {
    let multi_call = function_slice(
        NODE_SOURCE,
        "fn multi_call_blocking_inner<R: Request + Send + Sync + 'static>(",
        "    /// Send `msg` to `to` without waiting for a reply, awaiting ingress",
    )
    .lines()
    .map(str::trim_start)
    .collect::<Vec<_>>()
    .join("\n");

    let default_sender = concat!(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n",
        "let sender = CompletionSender::new_monitored(move |completion| {\n",
        "let _ = indexed_tx.send((index, completion));\n",
        "});",
    );
    let selected_sender = concat!(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n",
        "let sender = CompletionSender::new_monitored_owned(move |completion| {\n",
        "let _ = indexed_tx.send((index, completion));\n",
        "});",
    );
    let selected_reply = concat!(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n",
        "{\n",
        "decode_selected_call_reply::<R::Reply>(term)\n",
        "}",
    );
    let default_reply = concat!(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n",
        "{\n",
        "decode_call_reply::<R::Reply>(term.as_term())\n",
        "}",
    );
    let selected_reason = concat!(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n",
        "{\n",
        "Err(CallError::ServerDown(reason))\n",
        "}",
    );
    let default_reason = concat!(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n",
        "{\n",
        "Err(CallError::ServerDown(OwnedTerm::from_raw(reason.as_term())))\n",
        "}",
    );

    assert!(multi_call.contains(default_sender));
    assert!(multi_call.contains(selected_sender));
    assert_eq!(
        multi_call
            .matches("CompletionSender::new_monitored_owned")
            .count(),
        1,
    );
    assert_eq!(
        multi_call
            .matches("indexed_tx.send((index, completion))")
            .count(),
        2,
    );
    assert!(multi_call.contains(selected_reply));
    assert!(multi_call.contains(default_reply));
    assert!(multi_call.contains(selected_reason));
    assert!(multi_call.contains(default_reason));
    assert!(!multi_call.contains("indexed_tx.send((index, completion.clone()))"));
    assert!(!multi_call.contains("decode_selected_call_reply::<R::Reply>(term.clone())"));
    assert!(!multi_call.contains("CallError::ServerDown(reason.clone())"));
    assert_eq!(multi_call.matches("OffHeapTerm::detach").count(), 1);
    assert_eq!(multi_call.matches("OwnedTerm::from_raw").count(), 1);
    assert_eq!(multi_call.matches(".as_term()").count(), 2);
    assert!(!multi_call.contains("into_raw"));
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
