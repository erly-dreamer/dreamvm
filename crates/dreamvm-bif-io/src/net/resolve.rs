//! Hostname and resolver domain derivation following OTP `inet_config:init/0`.
//!
//! The launcher needs the host part of a bare `-name` or `-sname` before the
//! VM boots, so this module reproduces the stages of `inet_config` that do not
//! depend on a running `inet_db`: the OS hostname, the `domain` line of the
//! system `resolv.conf` (under `ERL_INET_ETC_DIR`), and the canonical-name
//! recovery through the host's native resolver. It does not read an `inetrc`
//! file (`ERL_INETRC` or `-kernel inetrc`); once the VM is up, OTP's own
//! `inet_config` applies that file as usual.

use std::path::{Path, PathBuf};

/// What `inet_config` derives about this box without an `inetrc`: the hostname
/// and resolver domain that `inet_db:gethostname/0` and
/// `inet_db:res_option(domain)` report once the kernel application has started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolverIdentity {
    /// The hostname as `inet_db:gethostname/0` reports it: the OS hostname up
    /// to the first `.`.
    pub hostname: String,
    /// The resolver domain as `inet_db:res_option(domain)` reports it. Empty
    /// when the resolver has none, which is the state OTP refuses a long node
    /// name in.
    pub domain: String,
}

fn os_hostname_full() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

fn resolver_etc_dir() -> PathBuf {
    std::env::var_os("ERL_INET_ETC_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc"))
}

/// Derive [`ResolverIdentity`] from this box, in `inet_config:init/0`'s order.
#[must_use]
pub fn resolver_identity() -> ResolverIdentity {
    resolver_identity_from(&resolver_etc_dir(), os_hostname_full, canonical_hostname_of)
}

fn resolver_identity_from(
    etc_dir: &Path,
    os_hostname: impl Fn() -> Option<String>,
    canonical: impl Fn(&str) -> Option<String>,
) -> ResolverIdentity {
    let (mut hostname, mut domain) =
        split_hostname(&os_hostname().unwrap_or_else(|| "nohost.nodomain".to_string()));

    if let Some(from_file) = resolv_conf_domain(&etc_dir.join("resolv.conf")) {
        domain = from_file;
    }

    if domain.is_empty()
        && let Some(canonical_name) = canonical(&hostname)
    {
        let (canonical_host, canonical_domain) = split_hostname(&canonical_name);
        hostname = canonical_host;
        if !canonical_domain.is_empty() {
            domain = canonical_domain;
        }
    }

    ResolverIdentity { hostname, domain }
}

fn split_hostname(name: &str) -> (String, String) {
    match name.split_once('.') {
        Some((host, domain)) => (host.to_owned(), domain.to_owned()),
        None => (name.to_owned(), String::new()),
    }
}

/// The last `domain` directive of a `resolv.conf`, as `inet_parse:resolv/1`
/// and `inet_db` apply it. OTP reads the file as bytes, ends a line at `\n`
/// (dropping a `\r` before it) and cuts it at its first `#`; tokens are
/// separated by spaces and tabs only, so a `\r` inside a line is token text.
/// A `domain` or `search` token with a byte outside the visible ASCII range
/// is refused by `inet_db`, which then applies none of the directives after it.
fn resolv_conf_domain(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let visible = |token: &[u8]| token.iter().all(|b| (0x21..=0x7e).contains(b));
    let mut domain = None;
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let line = match line.strip_suffix(b"\n") {
            Some(line) => line.strip_suffix(b"\r").unwrap_or(line),
            None => line,
        };
        let body = line.split(|&b| b == b'#').next().unwrap_or_default();
        let mut tokens = body
            .split(|b| matches!(b, b' ' | b'\t'))
            .filter(|t| !t.is_empty());
        match tokens.next() {
            Some(b"domain") => {
                if let (Some(value), None) = (tokens.next(), tokens.next()) {
                    if !visible(value) {
                        break;
                    }
                    domain = Some(String::from_utf8_lossy(value).into_owned());
                }
            }
            Some(b"search") if !tokens.all(visible) => break,
            _ => {}
        }
    }
    domain
}

fn canonical_hostname_of(host: &str) -> Option<String> {
    #[cfg(unix)]
    {
        crate::net::net_nif::canonical_hostname(host)
    }
    #[cfg(not(unix))]
    {
        let _ = host;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_domain_line_supplies_the_resolver_domain() {
        let dir = tempdir();
        let write = |body: &str| std::fs::write(dir.join("resolv.conf"), body).unwrap();
        let read = || resolv_conf_domain(&dir.join("resolv.conf"));

        write("search example.test\nnameserver 192.0.2.1\n");
        assert_eq!(read(), None, "a search list is not a domain");

        write("domain example.test\nnameserver 192.0.2.1\n");
        assert_eq!(read(), Some("example.test".to_owned()));

        write("domain a b\n");
        assert_eq!(read(), None, "a three-token domain line is skipped");
        write("domain\n");
        assert_eq!(read(), None);

        write("# domain commented.out\ndomain kept.example\t# trailing\n");
        assert_eq!(read(), Some("kept.example".to_owned()));
        write("domain cut#here\n");
        assert_eq!(read(), Some("cut".to_owned()));

        write("domain first.example\ndomain second.example\n");
        assert_eq!(read(), Some("second.example".to_owned()));

        std::fs::remove_file(dir.join("resolv.conf")).unwrap();
        assert_eq!(read(), None);
    }

    #[test]
    fn a_comment_that_is_not_utf8_does_not_hide_the_domain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf");
        let mut body = b"# caf\xe9 resolver\nnameserver 192.0.2.1\n".to_vec();
        body.extend_from_slice(b"domain kept.example\r\n");
        body.extend_from_slice(b"search \xff\xfe.example\n");
        std::fs::write(&path, &body).unwrap();
        assert_eq!(resolv_conf_domain(&path), Some("kept.example".to_owned()));

        // The comment is cut off before the line is read as text.
        std::fs::write(&path, b"domain example.test # caf\xe9\n").unwrap();
        assert_eq!(resolv_conf_domain(&path), Some("example.test".to_owned()));
    }

    #[test]
    fn an_invalid_domain_stops_the_directives_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf");
        std::fs::write(&path, b"domain bad\xffname.example\n").unwrap();
        assert_eq!(resolv_conf_domain(&path), None);

        std::fs::write(
            &path,
            b"domain first.example\ndomain bad\xffname\ndomain later.example\n",
        )
        .unwrap();
        assert_eq!(
            resolv_conf_domain(&path),
            Some("first.example".to_owned()),
            "the directives before the bad one stand, those after it do not"
        );
    }

    #[test]
    fn a_carriage_return_inside_a_line_is_token_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf");
        // `\r\n` ends a line; a lone `\r` neither ends nor separates tokens.
        std::fs::write(&path, b"domain crlf.example\r\n").unwrap();
        assert_eq!(resolv_conf_domain(&path), Some("crlf.example".to_owned()));
        std::fs::write(
            &path,
            b"domain good.example\ndomain bad\rname\ndomain later\n",
        )
        .unwrap();
        assert_eq!(
            resolv_conf_domain(&path),
            Some("good.example".to_owned()),
            "an embedded \\r makes the domain invalid and stops the file"
        );
        // A `\r` after a separator starts a token of its own.
        std::fs::write(&path, b"domain one.example \rx\n").unwrap();
        assert_eq!(resolv_conf_domain(&path), None);
        std::fs::write(&path, b"domain one.example\r").unwrap();
        assert_eq!(
            resolv_conf_domain(&path),
            None,
            "an unterminated \\r is text"
        );
    }

    #[test]
    fn an_invalid_search_stops_the_directives_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf");
        std::fs::write(
            &path,
            b"domain first.example\nsearch ok.example bad\xffname\ndomain later.example\n",
        )
        .unwrap();
        assert_eq!(resolv_conf_domain(&path), Some("first.example".to_owned()));
        std::fs::write(&path, b"search ok.example\ndomain later.example\n").unwrap();
        assert_eq!(resolv_conf_domain(&path), Some("later.example".to_owned()));
    }

    #[test]
    fn the_derivation_follows_inet_configs_order() {
        let dir = tempdir();
        let no_canonical = |_: &str| None;

        let id =
            resolver_identity_from(&dir, || Some("host.example.test".to_owned()), no_canonical);
        assert_eq!(id.hostname, "host");
        assert_eq!(id.domain, "example.test");

        std::fs::write(dir.join("resolv.conf"), "domain resolv.example\n").unwrap();
        let id =
            resolver_identity_from(&dir, || Some("host.example.test".to_owned()), no_canonical);
        assert_eq!(id.domain, "resolv.example");

        std::fs::write(dir.join("resolv.conf"), "search resolv.example\n").unwrap();
        let id = resolver_identity_from(&dir, || Some("test-host".to_owned()), no_canonical);
        assert_eq!(id.hostname, "test-host");
        assert_eq!(id.domain, "", "search does not qualify a long node name");

        let id = resolver_identity_from(
            &dir,
            || Some("test-host".to_owned()),
            |host| {
                assert_eq!(host, "test-host", "the recovery resolves gethostname()");
                Some("test-host.canonical.test".to_owned())
            },
        );
        assert_eq!(id.hostname, "test-host");
        assert_eq!(id.domain, "canonical.test");

        std::fs::write(dir.join("resolv.conf"), "domain resolv.example\n").unwrap();
        let id = resolver_identity_from(
            &dir,
            || Some("test-host".to_owned()),
            |_| panic!("the recovery must not run with a domain already set"),
        );
        assert_eq!(id.domain, "resolv.example");

        std::fs::remove_file(dir.join("resolv.conf")).unwrap();
        let id = resolver_identity_from(
            &dir,
            || Some("test-host".to_owned()),
            |_| Some("Test-host".to_owned()),
        );
        assert_eq!(id.hostname, "Test-host");
        assert_eq!(id.domain, "");

        let id = resolver_identity_from(&dir, || None, no_canonical);
        assert_eq!(id.hostname, "nohost");
        assert_eq!(id.domain, "nodomain");
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dream-resolv-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
