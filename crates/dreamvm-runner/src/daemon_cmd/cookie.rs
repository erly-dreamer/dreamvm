//! Cookies, the banner, and EPMD startup helpers.

use super::*;

/// Resolve the cookie when `~/.erlang.cookie` is missing, according to the
/// configured [`CookieMode`].
#[cfg(feature = "distribution")]
pub(super) fn resolve_missing_cookie(mode: CookieMode) -> Result<String, DaemonError> {
    match mode {
        CookieMode::AutoMint => {
            let c = erly_epmd::cookie::ensure_default().map_err(|e| {
                DaemonError::usage(format!("cannot read or create ~/.erlang.cookie: {e}"))
            })?;
            daemon_note!("dreamvm daemon: minted new ~/.erlang.cookie");
            Ok(c.as_atom().as_str().to_owned())
        }
        CookieMode::WarnIfMissing => {
            tracing::warn!(
                "no ~/.erlang.cookie found; using the empty authentication cookie. \
                 Only peers with the same cookie can authenticate \
                 (set [security] cookie_mode = \"auto_mint\" or supply --cookie to suppress this)"
            );
            Ok(String::new())
        }
        CookieMode::FailIfMissing => {
            tracing::error!(
                "no ~/.erlang.cookie found and cookie_mode = \"fail_if_missing\"; \
                 refusing to start -- create ~/.erlang.cookie or set \
                 [security] cookie_mode = \"auto_mint\""
            );
            Err(DaemonError::usage(
                "no ~/.erlang.cookie found and cookie_mode = \"fail_if_missing\"; \
                 refusing to start",
            ))
        }
    }
}

/// Handle the case where `~/.erlang.cookie` exists but has wrong Unix
/// permissions (`mode & 0o077 != 0`), according to the configured
/// [`CookieMode`].
#[cfg(feature = "distribution")]
pub(super) fn resolve_bad_perm_cookie(
    mode: u32,
    cookie_mode: CookieMode,
) -> Result<String, DaemonError> {
    #[cfg(not(unix))]
    {
        let _ = mode;
        let _ = cookie_mode;
        return erly_epmd::cookie::read_default_ignore_perms()
            .map(|c| c.as_atom().as_str().to_owned())
            .map_err(|e| DaemonError::usage(format!("cannot read ~/.erlang.cookie: {e}")));
    }

    #[cfg(unix)]
    match cookie_mode {
        CookieMode::AutoMint | CookieMode::WarnIfMissing => {
            tracing::warn!(
                cookie_file_mode = format!("{mode:#o}"),
                "~/.erlang.cookie has wrong access permissions (OTP requires mode & 0o077 == 0); \
                 proceeding anyway -- fix with: chmod 0600 ~/.erlang.cookie"
            );
            erly_epmd::cookie::read_default_ignore_perms()
                .map(|c| c.as_atom().as_str().to_owned())
                .map_err(|e| {
                    DaemonError::usage(format!(
                        "cannot read ~/.erlang.cookie (ignoring permissions): {e}"
                    ))
                })
        }
        CookieMode::FailIfMissing => {
            tracing::error!(
                cookie_file_mode = format!("{mode:#o}"),
                "~/.erlang.cookie has wrong access permissions and cookie_mode = \
                 \"fail_if_missing\"; refusing to start -- fix with: chmod 0600 \
                 ~/.erlang.cookie"
            );
            Err(DaemonError::usage(format!(
                "~/.erlang.cookie has wrong access permissions (mode {mode:#o}); \
                 refusing to start (cookie_mode = \"fail_if_missing\") -- \
                 fix with: chmod 0600 ~/.erlang.cookie"
            )))
        }
    }
}

/// Print the startup banner: node name, version, OTP-compat line.
pub(super) fn print_banner(config: &VmConfig) {
    let node = config.node.as_deref().unwrap_or("nonode@nohost");
    let tls = if config.dist.tls.is_some() {
        " +tls"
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
                daemon_note!("dreamvm daemon: using cookie from ~/.erlang.cookie");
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
                    "cannot read ~/.erlang.cookie: {error}"
                )));
            }
        },
    };
    Ok(cookie)
}
