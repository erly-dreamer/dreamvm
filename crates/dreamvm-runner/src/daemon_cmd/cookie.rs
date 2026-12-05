//! Cookies, the banner, and EPMD startup helpers.

use super::*;

/// Resolve the cookie when `~/.erlang.cookie` is missing, according to the
/// configured [`CookieMode`].
#[cfg(feature = "distribution")]
pub(super) fn resolve_missing_cookie(mode: CookieMode) -> Result<String, DaemonError> {
    match mode {
        CookieMode::AutoMint => {
            let c = erly_epmd::cookie::ensure_default().map_err(|e| {
                DaemonError::usage(format!("cannot read or create the Erlang cookie file: {e}"))
            })?;
            // `ensure_default` returns an existing cookie unchanged, so this
            // note reports the outcome only, not whether the file was created.
            // The search may have taken the home path or the XDG path, so the
            // note names no path.
            daemon_note!(
                "dreamvm daemon: the Erlang cookie file is ready (cookie_mode = auto-mint)"
            );
            Ok(c.as_atom().as_str().to_owned())
        }
        CookieMode::WarnIfMissing => {
            tracing::warn!(
                "no Erlang cookie file found; using the empty authentication cookie. \
                 Only peers with the same cookie can authenticate \
                 (set [node] cookie_mode = \"auto-mint\" or supply --cookie to suppress this)"
            );
            Ok(String::new())
        }
        CookieMode::FailIfMissing => {
            tracing::error!(
                "no Erlang cookie file found and cookie_mode = \"fail-if-missing\"; \
                 refusing to start -- create the Erlang cookie file or set \
                 [node] cookie_mode = \"auto-mint\""
            );
            Err(DaemonError::usage(
                "no Erlang cookie file found and cookie_mode = \"fail-if-missing\"; \
                 refusing to start",
            ))
        }
    }
}

/// Handle the case where the Erlang cookie file exists but has wrong Unix
/// permissions (`mode & 0o077 != 0`), according to the configured
/// [`CookieMode`].
///
/// The cookie search consults `$HOME/.erlang.cookie` first and an XDG location
/// second, and the typed error carries the mode but not which path was
/// rejected, so these diagnostics name the file generically.
#[cfg(feature = "distribution")]
pub(super) fn resolve_bad_perm_cookie(
    mode: u32,
    cookie_mode: CookieMode,
) -> Result<String, DaemonError> {
    // Unreachable in practice for this caller: `CookieError::BadPermissions`
    // is only produced by the Unix-gated mode check in `erly_epmd`, and this
    // helper is only invoked for that error. The fallback keeps the non-Unix
    // build compiling; it simply reads the cookie without permission checks.
    #[cfg(not(unix))]
    {
        let _ = mode;
        let _ = cookie_mode;
        return erly_epmd::cookie::read_default_ignore_perms()
            .map(|c| c.as_atom().as_str().to_owned())
            .map_err(|e| DaemonError::usage(format!("cannot read the Erlang cookie file: {e}")));
    }

    #[cfg(unix)]
    match cookie_mode {
        CookieMode::AutoMint | CookieMode::WarnIfMissing => {
            tracing::warn!(
                cookie_file_mode = format!("{mode:#o}"),
                "the Erlang cookie file has wrong access permissions \
                 (OTP requires mode & 0o077 == 0); proceeding anyway -- \
                 fix with: chmod 0600 <cookie file>"
            );
            erly_epmd::cookie::read_default_ignore_perms()
                .map(|c| c.as_atom().as_str().to_owned())
                .map_err(|e| {
                    DaemonError::usage(format!(
                        "cannot read the Erlang cookie file (ignoring permissions): {e}"
                    ))
                })
        }
        CookieMode::FailIfMissing => {
            tracing::error!(
                cookie_file_mode = format!("{mode:#o}"),
                "the Erlang cookie file has wrong access permissions and cookie_mode = \
                 \"fail-if-missing\"; refusing to start -- fix with: chmod 0600 \
                 <cookie file>"
            );
            Err(DaemonError::usage(format!(
                "the Erlang cookie file has wrong access permissions (mode {mode:#o}); \
                 refusing to start (cookie_mode = \"fail-if-missing\") -- \
                 fix with: chmod 0600 <cookie file>"
            )))
        }
    }
}

/// Print the startup banner: node name, version, OTP-compat line.
pub(super) fn print_banner(config: &VmConfig) {
    let node = config.node.as_deref().unwrap_or("nonode@nohost");
    // The banner precedes distribution startup, so this marks TLS as
    // configured, not as the active transport.
    let tls = if config.dist.tls.is_some() {
        " +tls(configured)"
    } else {
        ""
    };
    daemon_note!("DREAM {} -- node {node}{tls}", env!("CARGO_PKG_VERSION"));
    daemon_note!("BEAM-compatible VM (OTP-compat dist; -proto_dist inet_tls when [node.tls] set)");
}

/// Decide whether to embed EPMD and, if so, bind + serve the in-process erly
/// EPMD daemon at the configured address.
#[cfg(feature = "distribution")]
pub(super) async fn acquire_epmd(
    mode: EpmdMode,
    epmd_addr: SocketAddr,
) -> Result<EpmdLease, DaemonError> {
    let strategy = match mode {
        EpmdMode::Auto => EpmdStrategy::Auto,
        EpmdMode::Embedded => EpmdStrategy::Embedded,
        EpmdMode::Private => EpmdStrategy::Private,
        EpmdMode::External | EpmdMode::None => EpmdStrategy::External,
    };
    EpmdLease::start(strategy, epmd_addr)
        .await
        .map_err(|error| DaemonError::load(format!("EPMD startup failed: {error}")))
}

/// Run the command selected by `erl -epmd COMMAND` at the erlexec boundary.
#[cfg(unix)]
pub(super) fn start_custom_epmd(command: &str) -> Result<(), DaemonError> {
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .status()
        .map(|_| ())
        .map_err(|error| {
            DaemonError::load(format!(
                "could not run custom EPMD command {command:?}: {error}"
            ))
        })
}

/// Resolve the cookie used by one statically named configured node.
#[cfg(feature = "distribution")]
pub(super) fn resolve_configured_cookie(config: &VmConfig) -> Result<String, DaemonError> {
    let cookie = match config.cookie.clone() {
        Some(explicit) => explicit,
        None => match erly_epmd::cookie::read_default() {
            Ok(cookie) => {
                // The search may have taken the home path or the XDG path,
                // so the note names no path.
                daemon_note!("dreamvm daemon: using the Erlang cookie file");
                cookie.as_atom().as_str().to_owned()
            }
            Err(erly_epmd::cookie::CookieError::NotFound) => {
                resolve_missing_cookie(config.security.cookie_mode)?
            }
            Err(erly_epmd::cookie::CookieError::BadPermissions { mode }) => {
                resolve_bad_perm_cookie(mode, config.security.cookie_mode)?
            }
            Err(error) => {
                return Err(DaemonError::usage(format!(
                    "cannot read the Erlang cookie file: {error}"
                )));
            }
        },
    };
    Ok(cookie)
}
