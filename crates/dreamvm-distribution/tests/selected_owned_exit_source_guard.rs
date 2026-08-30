//! Exact source contract for selected destination-owned exit conversion.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_connection_exits_consume_owned_reasons_after_routing() {
    let client = include_str!("../src/client.rs");
    let spawn = between(
        client,
        "pub async fn send_spawn_link_exit_owned(",
        "pub async fn send_exit2(",
    );
    let exit2 = between(
        client,
        "pub async fn send_exit2_owned(",
        "pub async fn send_exit2_alias(",
    );
    let alias = between(
        client,
        "pub async fn send_exit2_alias_owned(",
        "pub async fn send_unlink(",
    );
    let exit2_preencoded = between(
        client,
        "pub async fn send_exit2_preencoded(",
        "pub async fn send_exit2_alias(",
    );
    let alias_preencoded = between(
        client,
        "pub async fn send_exit2_alias_preencoded(",
        "pub async fn send_unlink(",
    );

    for body in [spawn, exit2, alias] {
        let route = body.find("self.ensure_routable()?").unwrap();
        let conversion = body.find("owned_to_etf(reason)?").unwrap();
        assert!(route < conversion);
        assert!(!body.contains("OffHeapTerm"));
        assert!(!body.contains("&Term"));
        assert!(!body.contains(".as_term()"));
        assert!(!body.contains("into_term()"));
    }
    assert!(
        spawn.find("owned_to_etf(reason)?").unwrap() < spawn.find("dist_links.remove").unwrap()
    );
    assert!(exit2.find("owned_to_etf(reason)?").unwrap() < exit2.find("dispatch_control").unwrap());
    assert!(alias.find("DFlag::AltactSig").unwrap() < alias.find("owned_to_etf(reason)?").unwrap());
    assert!(exit2_preencoded.contains("trace_token"));
    assert!(exit2_preencoded.contains("choose_exit2_signal("));
    assert!(alias_preencoded.contains("trace_token,"));
    assert!(alias_preencoded.contains("DistMessage::AltactSigSend"));
}

#[test]
fn selected_distribution_feature_stays_at_the_codec_boundary() {
    let manifest = include_str!("../Cargo.toml");
    let selected = between(
        manifest,
        "term-heap-kernel-migration = [",
        "]\n\n[dependencies]",
    );
    assert!(selected.contains("dreamvm-etf/term-heap-kernel-migration"));
    assert!(selected.contains("dreamvm-term/term-heap-kernel-migration"));
    assert!(selected.contains("dreamvm-process/term-heap-kernel-migration"));
    assert!(selected.contains("dreamvm-resources/term-heap-kernel-migration"));

    let conversion = include_str!("../src/term_conv.rs");
    let owned = between(
        conversion,
        "pub fn owned_to_etf(term: OwnedTerm)",
        "// ---------------------------------------------------------------------------",
    );
    assert!(owned.contains("dreamvm_etf::owned_to_etf(term)?"));
    assert!(!owned.contains("ProcessHeap"));
    assert!(!owned.contains("OffHeapTerm"));
}
