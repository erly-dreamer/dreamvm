//! TLS distribution configuration for [`OtpFixture`](crate::otp_harness::OtpFixture).
//!
//! [`OtpTlsConfig`] describes the certificate material and TLS options needed
//! to boot an OTP node with `inet_tls_dist` enabled via
//! `-proto_dist inet_tls -ssl_dist_optfile <path>`.
//!
//! [`render_ssl_dist_conf`] produces the `[{client, [...]}, {server, [...]}]`
//! Erlang-term string that OTP's `-ssl_dist_optfile` expects. The renderer
//! is pure: it composes a string from the caller-supplied paths and settings,
//! no filesystem I/O. The actual write-to-disk step happens in
//! [`OtpFixture::start`](crate::otp_harness::OtpFixture::start) once a per-fixture
//! tempdir is available.
//!
//! ## OTP reference
//!
//! OTP reads `-ssl_dist_optfile` via `inet_tls_dist.erl`'s
//! `get_ssl_options/1`, which calls `file:consult(Path)` and maps the
//! resulting term into `ssl:connect` / `ssl:ssl_accept` options. The
//! `[{client, Options}, {server, Options}]` shape is the canonical two-
//! section form used in `crypto/test/` fixtures across OTP 25+.

use std::path::PathBuf;

// ---------------------------------------------------------------------------
// TlsVersion
// ---------------------------------------------------------------------------

/// A TLS protocol version recognised by OTP's `ssl_dist_optfile` `versions`
/// list.
///
/// Maps to the OTP atom forms: `'tlsv1.2'` and `'tlsv1.3'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsVersion {
    /// TLS 1.2 (`'tlsv1.2'`).
    Tls1_2,
    /// TLS 1.3 (`'tlsv1.3'`).
    Tls1_3,
}

impl TlsVersion {
    /// Return the OTP atom string for this version (used in ssl_dist.conf).
    pub fn as_otp_atom(&self) -> &'static str {
        match self {
            TlsVersion::Tls1_2 => "'tlsv1.2'",
            TlsVersion::Tls1_3 => "'tlsv1.3'",
        }
    }
}

// ---------------------------------------------------------------------------
// OtpTlsConfig
// ---------------------------------------------------------------------------

/// Certificate material and TLS options for `OtpNodeSpec::with_tls`.
///
/// All fields are `pub` -- this is test scaffolding, not production API.
/// Build with struct literal syntax or `Default::default()` and override
/// the fields you need.
///
/// ## Example
///
/// ```no_run
/// use dreamvm_test_support::otp_harness::otp_tls::{OtpTlsConfig, TlsVersion};
/// use std::path::PathBuf;
///
/// let cfg = OtpTlsConfig {
///     cacert_path: PathBuf::from("fixtures/tls/ca.pem"),
///     server_cert_path: PathBuf::from("fixtures/tls/server.pem"),
///     server_key_path: PathBuf::from("fixtures/tls/server.key"),
///     client_cert_path: PathBuf::from("fixtures/tls/client.pem"),
///     client_key_path: PathBuf::from("fixtures/tls/client.key"),
///     ..Default::default()
/// };
/// ```
#[derive(Debug, Clone)]
pub struct OtpTlsConfig {
    /// Path to the PEM-encoded CA certificate used to verify peer certificates.
    pub cacert_path: PathBuf,
    /// Path to the PEM-encoded server certificate chain.
    pub server_cert_path: PathBuf,
    /// Path to the PEM-encoded server private key.
    pub server_key_path: PathBuf,
    /// Path to the PEM-encoded client certificate chain.
    pub client_cert_path: PathBuf,
    /// Path to the PEM-encoded client private key.
    pub client_key_path: PathBuf,
    /// Whether to require and verify peer certificates in both directions.
    ///
    /// `true` maps to `verify_peer` in both the `client` and `server`
    /// sections, plus `fail_if_no_peer_cert, true` in the `server` section
    /// only. OTP rejects `fail_if_no_peer_cert` as a client-side option
    /// (`{error, {option, server_only, fail_if_no_peer_cert}}`), so the
    /// renderer gates the entry to the server section.
    /// `false` maps to `verify_none` + no `fail_if_no_peer_cert` entry.
    ///
    /// Default: `true`.
    pub verify_peer: bool,
    /// TLS protocol versions to advertise in the `versions` list.
    ///
    /// Each entry maps to an OTP atom like `'tlsv1.2'` or `'tlsv1.3'`.
    ///
    /// Default: `[Tls1_2, Tls1_3]`.
    pub tls_versions: Vec<TlsVersion>,
}

impl Default for OtpTlsConfig {
    fn default() -> Self {
        Self {
            cacert_path: PathBuf::new(),
            server_cert_path: PathBuf::new(),
            server_key_path: PathBuf::new(),
            client_cert_path: PathBuf::new(),
            client_key_path: PathBuf::new(),
            verify_peer: true,
            tls_versions: vec![TlsVersion::Tls1_2, TlsVersion::Tls1_3],
        }
    }
}

// ---------------------------------------------------------------------------
// Renderer
// ---------------------------------------------------------------------------

/// Render an `ssl_dist.conf` string for [`OtpTlsConfig`].
///
/// Produces the `[{client, [...]}, {server, [...]}]` Erlang-term shape
/// that OTP's `-ssl_dist_optfile` reads via `file:consult/1`. The caller
/// is responsible for writing the result to a file whose path is then
/// passed to `erl` as `-ssl_dist_optfile <path>`.
///
/// `fail_if_no_peer_cert` is gated to the server section only: OTP's
/// `ssl:connect` rejects it as a server-only option when present in
/// the client section.
pub fn render_ssl_dist_conf(cfg: &OtpTlsConfig) -> String {
    let ca = cfg.cacert_path.display();
    let server_cert = cfg.server_cert_path.display();
    let server_key = cfg.server_key_path.display();
    let client_cert = cfg.client_cert_path.display();
    let client_key = cfg.client_key_path.display();

    let versions_list = cfg
        .tls_versions
        .iter()
        .map(|v| v.as_otp_atom())
        .collect::<Vec<_>>()
        .join(",");

    let (verify_atom, server_fail_cert_entry) = if cfg.verify_peer {
        // `fail_if_no_peer_cert` is a server-only ssl option (OTP ssl docs,
        // ssl:connect/3 rejects it with `{error, {option, server_only,
        // fail_if_no_peer_cert}}`). Gate it to the server section only.
        ("verify_peer", "{fail_if_no_peer_cert, true},")
    } else {
        ("verify_none", "")
    };

    format!(
        concat!(
            "[",
            "{{client, [",
            "{{cacertfile, \"{ca}\"}},",
            "{{certfile, \"{client_cert}\"}},",
            "{{keyfile, \"{client_key}\"}},",
            "{{verify, {verify}}},",
            "{{versions, [{versions}]}}",
            "]}},",
            "{{server, [",
            "{{cacertfile, \"{ca}\"}},",
            "{{certfile, \"{server_cert}\"}},",
            "{{keyfile, \"{server_key}\"}},",
            "{{verify, {verify}}},",
            "{server_fail_cert}",
            "{{versions, [{versions}]}}",
            "]}}",
            "]."
        ),
        ca = ca,
        client_cert = client_cert,
        client_key = client_key,
        server_cert = server_cert,
        server_key = server_key,
        verify = verify_atom,
        server_fail_cert = server_fail_cert_entry,
        versions = versions_list,
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> OtpTlsConfig {
        OtpTlsConfig {
            cacert_path: PathBuf::from("/fixtures/tls/ca.pem"),
            server_cert_path: PathBuf::from("/fixtures/tls/server.pem"),
            server_key_path: PathBuf::from("/fixtures/tls/server.key"),
            client_cert_path: PathBuf::from("/fixtures/tls/client.pem"),
            client_key_path: PathBuf::from("/fixtures/tls/client.key"),
            verify_peer: true,
            tls_versions: vec![TlsVersion::Tls1_2, TlsVersion::Tls1_3],
        }
    }

    #[test]
    fn render_produces_expected_shape() {
        let cfg = test_cfg();
        let rendered = render_ssl_dist_conf(&cfg);

        // Top-level shape.
        assert!(
            rendered.starts_with("[{client,"),
            "should start with client section: {rendered}"
        );
        assert!(
            rendered.ends_with("}].\n") || rendered.ends_with("}]."),
            "should end with closing bracket and period: {rendered}"
        );

        // CA cert appears exactly once in each section: two occurrences
        // anywhere do not prove both roles are covered.
        let server_pos = rendered.find("{server,").expect("server section present");
        let ca_entry = "{cacertfile, \"/fixtures/tls/ca.pem\"}";
        let client_ca = rendered[..server_pos].matches(ca_entry).count();
        let server_ca = rendered[server_pos..].matches(ca_entry).count();
        assert_eq!(
            (client_ca, server_ca),
            (1, 1),
            "expected one client and one server cacertfile entry: {rendered}"
        );

        // verify_peer appears in both sections.
        let peer_count = rendered.matches("{verify, verify_peer}").count();
        assert_eq!(peer_count, 2, "should have verify_peer in both sections");

        // fail_if_no_peer_cert is server-only; it must appear exactly once
        // (in the server section), never in the client section.
        let fail_count = rendered.matches("{fail_if_no_peer_cert, true}").count();
        assert_eq!(
            fail_count, 1,
            "fail_if_no_peer_cert is server-only: should appear exactly once"
        );
        // Confirm it is in the server section, not the client section.
        let server_pos = rendered.find("{server,").expect("server section present");
        let fail_pos = rendered
            .find("{fail_if_no_peer_cert, true}")
            .expect("fail_if_no_peer_cert present");
        assert!(
            fail_pos > server_pos,
            "fail_if_no_peer_cert must be in the server section"
        );

        // Both TLS versions present.
        assert!(
            rendered.contains("'tlsv1.2'"),
            "should contain tlsv1.2: {rendered}"
        );
        assert!(
            rendered.contains("'tlsv1.3'"),
            "should contain tlsv1.3: {rendered}"
        );
    }

    #[test]
    fn render_verify_none_omits_fail_cert() {
        let cfg = OtpTlsConfig {
            verify_peer: false,
            ..test_cfg()
        };
        let rendered = render_ssl_dist_conf(&cfg);

        // verify_none in both sections.
        let none_count = rendered.matches("{verify, verify_none}").count();
        assert_eq!(none_count, 2, "should have verify_none in both sections");

        // No fail_if_no_peer_cert entry.
        assert!(
            !rendered.contains("fail_if_no_peer_cert"),
            "verify_none should omit fail_if_no_peer_cert: {rendered}"
        );
    }

    #[test]
    fn render_fail_cert_absent_from_client_section() {
        // Regression: `fail_if_no_peer_cert` is a server-only ssl option.
        // OTP's `ssl:connect` returns `{error, {option, server_only,
        // fail_if_no_peer_cert}}` if the option appears in the client
        // section; `net_kernel:connect_node` returns `false` without
        // connecting. The renderer must gate this option to the server
        // section only.
        let cfg = test_cfg();
        let rendered = render_ssl_dist_conf(&cfg);

        // Use the `{server,` marker as the client/server boundary.
        let server_start = rendered.find("{server,").expect("{server, section present");
        let client_section = &rendered[..server_start];
        let server_section = &rendered[server_start..];

        assert!(
            !client_section.contains("fail_if_no_peer_cert"),
            "fail_if_no_peer_cert must not appear in the client section: {rendered}"
        );
        assert!(
            server_section.contains("{fail_if_no_peer_cert, true}"),
            "fail_if_no_peer_cert must appear in the server section: {rendered}"
        );
    }

    #[test]
    fn render_single_tls_version() {
        let cfg = OtpTlsConfig {
            tls_versions: vec![TlsVersion::Tls1_2],
            ..test_cfg()
        };
        let rendered = render_ssl_dist_conf(&cfg);

        assert!(
            rendered.contains("'tlsv1.2'"),
            "should contain tlsv1.2: {rendered}"
        );
        assert!(
            !rendered.contains("'tlsv1.3'"),
            "should not contain tlsv1.3 when only 1.2 requested: {rendered}"
        );
    }

    /// Round-trip the rendered conf through `erly_etf::consult::parse_terms` to
    /// catch malformed bracket / comma issues that structural string-match
    /// assertions miss. The OTP TLS option reader expects exactly one
    /// top-level term in `ssl_dist.conf`; our renderer produces exactly one
    /// term (the outer list), and this test enforces that here too.
    #[test]
    fn render_parses_as_erlang_term() {
        use erly_etf::Term;
        use erly_etf::consult::parse_terms;

        let cfg = test_cfg();
        let rendered = render_ssl_dist_conf(&cfg);

        let terms = parse_terms(rendered.as_bytes()).unwrap_or_else(|e| {
            panic!("ssl_dist.conf did not parse as Erlang terms: {e}\nRendered:\n{rendered}")
        });

        assert_eq!(
            terms.len(),
            1,
            "expected exactly one top-level term; got {}: {rendered}",
            terms.len()
        );

        // The top-level term must be a proper 2-element list.
        let Term::List { elements, tail } = &terms[0] else {
            panic!(
                "top-level term is not a list: {:?}\nRendered:\n{rendered}",
                terms[0]
            );
        };
        assert!(
            matches!(**tail, Term::Nil),
            "top-level list must be proper: {rendered}"
        );
        assert_eq!(
            elements.len(),
            2,
            "expected 2-element list (client + server); got {}: {rendered}",
            elements.len()
        );

        // Zip the sections with the expected tags: one `client` then one
        // `server`, each a 2-tuple carrying a proper, nonempty list of
        // `{Key, Value}` options, with exactly one matching cacertfile.
        for (elem, expected_tag) in elements.iter().zip(["client", "server"]) {
            let Term::Tuple(tuple_elems) = elem else {
                panic!("section is not a tuple: {elem:?}\nRendered:\n{rendered}");
            };
            assert_eq!(
                tuple_elems.len(),
                2,
                "section must be a tag + options 2-tuple: {rendered}"
            );
            let Term::Atom(tag) = &tuple_elems[0] else {
                panic!(
                    "section tag is not an atom: {:?}\nRendered:\n{rendered}",
                    tuple_elems[0]
                );
            };
            let tag_str = std::str::from_utf8(tag.as_bytes()).unwrap_or("<invalid utf8>");
            assert_eq!(
                tag_str, expected_tag,
                "sections must appear as client then server: {rendered}"
            );
            let Term::List {
                elements: options,
                tail: options_tail,
            } = &tuple_elems[1]
            else {
                panic!(
                    "section options are not a list: {:?}\nRendered:\n{rendered}",
                    tuple_elems[1]
                );
            };
            assert!(
                matches!(**options_tail, Term::Nil),
                "option list must be proper: {rendered}"
            );
            assert!(
                !options.is_empty(),
                "section must carry at least one option: {rendered}"
            );
            let mut ca_entries = 0;
            for option in options.iter() {
                let Term::Tuple(pair) = option else {
                    panic!("option is not a tuple: {option:?}\nRendered:\n{rendered}");
                };
                assert_eq!(
                    pair.len(),
                    2,
                    "option must be an {{Atom, Value}} pair: {rendered}"
                );
                let Term::Atom(key) = &pair[0] else {
                    panic!(
                        "option key is not an atom: {:?}\nRendered:\n{rendered}",
                        pair[0]
                    );
                };
                if std::str::from_utf8(key.as_bytes()) != Ok("cacertfile") {
                    continue;
                }
                ca_entries += 1;
                let Term::List {
                    elements: chars,
                    tail: chars_tail,
                } = &pair[1]
                else {
                    panic!(
                        "cacertfile value must be a charlist path: {:?}\nRendered:\n{rendered}",
                        pair[1]
                    );
                };
                assert!(
                    matches!(**chars_tail, Term::Nil),
                    "cacertfile path charlist must be proper: {rendered}"
                );
                let path = chars
                    .iter()
                    .map(|c| match c {
                        Term::SmallInteger(b) => *b as char,
                        other => panic!("non-byte in cacertfile path: {other:?}"),
                    })
                    .collect::<String>();
                assert_eq!(
                    path, "/fixtures/tls/ca.pem",
                    "cacertfile must name the staged CA: {rendered}"
                );
            }
            assert_eq!(
                ca_entries, 1,
                "exactly one cacertfile option per role: {rendered}"
            );
        }
    }
}
