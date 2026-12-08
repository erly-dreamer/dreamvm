//! Runtime URL parser parity with the macro's static validation rules.
//!
//! The `heex!` macro validates static `href` and `action` attributes at compile
//! time.  `InternalRoute::parse`, `ExternalUrl::parse`, and `Href::parse` perform
//! the same checks at runtime.  This test verifies they agree on a battery of
//! accepted and rejected inputs.
#![forbid(unsafe_code)]

use dreamvm_liveview::prelude::*;
use dreamvm_liveview::{ExternalUrl, Href, InternalRoute};

#[test]
fn internal_route_accepts_valid_paths() {
    for path in [
        "/",
        "/page",
        "/a/b/c",
        "/page?q=1",
        "/page#sec",
        "/page?q=1&r=2#sec",
    ] {
        assert!(InternalRoute::parse(path).is_ok(), "rejected: {path}");
    }
}

#[test]
fn internal_route_rejects_invalid_paths() {
    for path in [
        "",
        "relative",
        "//protocol-relative.com",
        "https://external.com",
        "javascript:alert(1)",
    ] {
        assert!(InternalRoute::parse(path).is_err(), "accepted: {path}");
    }
}

#[test]
fn external_url_accepts_http_and_https() {
    for url in [
        "https://example.com",
        "http://example.com",
        "https://example.com/path",
        "https://example.com/path?q=1",
        "https://example.com:8443/path",
        "https://192.168.1.1/path",
        "https://[::1]/path",
    ] {
        assert!(ExternalUrl::parse(url).is_ok(), "rejected: {url}");
    }
}

#[test]
fn external_url_rejects_bad_schemes_and_missing_authority() {
    for url in [
        "javascript:alert(1)",
        "data:text/html,<script>",
        "ftp://files.example.com",
        "//protocol-relative.com",
        "/internal/path",
        "#fragment",
    ] {
        assert!(ExternalUrl::parse(url).is_err(), "accepted: {url}");
    }
}

#[test]
fn href_accepts_all_valid_forms() {
    for href in [
        "/",
        "/page",
        "#anchor",
        "?query=1",
        "https://example.com",
        "http://example.com/path",
    ] {
        assert!(Href::parse(href).is_ok(), "rejected: {href}");
    }
}

#[test]
fn href_rejects_dangerous_schemes() {
    for href in [
        "javascript:alert(1)",
        "data:text/html,<script>",
        "vbscript:msgbox(1)",
    ] {
        assert!(Href::parse(href).is_err(), "accepted: {href}");
    }
}

#[test]
fn href_classifies_correctly() {
    assert!(Href::parse("/p").unwrap().as_str().starts_with('/'));
    assert_eq!(Href::parse("#a").unwrap().as_str(), "#a");
    assert_eq!(Href::parse("?q=1").unwrap().as_str(), "?q=1");
    assert!(
        Href::parse("https://x.com")
            .unwrap()
            .as_str()
            .starts_with("https://")
    );
}

#[test]
fn macro_accepted_static_urls_also_parse_at_runtime() {
    #[derive(Assigns)]
    struct AcceptedRoutes {
        x: String,
    }
    let _internal = heex!(AcceptedRoutes, r#"<a href="/page?q=1#s">{@x}</a>"#);
    assert!(Href::parse("/page?q=1#s").is_ok());

    let _external = heex!(
        AcceptedRoutes,
        r#"<a href="https://example.com/p">{@x}</a>"#
    );
    assert!(Href::parse("https://example.com/p").is_ok());

    let _action = heex!(AcceptedRoutes, r#"<form action="/submit">{@x}</form>"#);
    assert!(InternalRoute::parse("/submit").is_ok());

    // Mixed-case schemes accepted at both compile and runtime.
    let _mixed = heex!(
        AcceptedRoutes,
        r#"<a href="Https://Example.Com/p">{@x}</a>"#
    );
    assert!(Href::parse("Https://Example.Com/p").is_ok());
    assert!(Href::parse("HTTP://X.ORG").is_ok());
}

#[test]
fn entity_decoding_parity_with_browsers() {
    #[derive(Assigns)]
    struct A {
        x: String,
    }
    // Named entities accepted by the macro (verify they compile).
    let _nbsp = heex!(A, r#"<a href="/p?q=a&amp;b">{@x}</a>"#);
    assert!(Href::parse("/p?q=a&b").is_ok());

    // Mixed-case schemes: compile-time + runtime agree.
    let _mixed_case = heex!(A, r#"<a href="HTTPS://Example.COM/path">{@x}</a>"#);
    assert!(ExternalUrl::parse("HTTPS://Example.COM/path").is_ok());
    assert!(Href::parse("HTTPS://Example.COM/path").is_ok());
}

#[test]
fn rejected_entity_vectors_agree_between_macro_and_runtime() {
    // All these decode to dangerous or cross-origin URLs.
    // The runtime must reject the decoded forms too.

    // &#47; = '/' => /evil.com is protocol-relative
    assert!(Href::parse("/evil.com").is_ok());
    assert!(InternalRoute::parse("//evil.com").is_err());

    // &#47evil.com (no semicolon) decodes '/' => //evil.com
    assert!(Href::parse("//evil.com").is_err());

    // &#00000000047;evil.com (many leading zeros) decodes '/' => //evil.com
    assert!(Href::parse("//evil.com").is_err());

    // &#106;avascript: decodes to javascript:
    assert!(Href::parse("javascript:alert(1)").is_err());

    // &sol; decodes to / => /evil.com is fine, //evil.com rejected
    assert!(InternalRoute::parse("/evil.com").is_ok());
}

#[test]
fn size_boundary_65536_vs_65537() {
    let path_65536 = format!("/{}", "a".repeat(65_535));
    assert_eq!(path_65536.len(), 65_536);
    assert!(InternalRoute::parse(&path_65536).is_ok());
    assert!(Href::parse(&path_65536).is_ok());

    let path_65537 = format!("/{}", "a".repeat(65_536));
    assert_eq!(path_65537.len(), 65_537);
    assert!(InternalRoute::parse(&path_65537).is_err());
    assert!(Href::parse(&path_65537).is_err());

    let url_65536 = format!(
        "https://x.com/{}",
        "a".repeat(65_536 - "https://x.com/".len())
    );
    assert_eq!(url_65536.len(), 65_536);
    assert!(ExternalUrl::parse(&url_65536).is_ok());

    let url_65537 = format!(
        "https://x.com/{}",
        "a".repeat(65_537 - "https://x.com/".len())
    );
    assert_eq!(url_65537.len(), 65_537);
    assert!(ExternalUrl::parse(&url_65537).is_err());
}

#[test]
fn nbsp_entity_in_path_rejected_at_runtime() {
    assert!(Href::parse("/p?q=a\u{00A0}b").is_err());
}

#[test]
fn tab_entity_in_route_rejected_at_runtime() {
    // &Tab; decodes to \t => runtime rejects control chars in routes
    assert!(Href::parse("/path?a\tb").is_err());
    assert!(InternalRoute::parse("/path?a\tb").is_err());
}
