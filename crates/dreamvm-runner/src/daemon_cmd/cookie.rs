//! Cookies, the banner, and EPMD startup helpers.

use dreamvm_resources::env_store::EnvStore;

use super::guest_args::GuestArgs;
use super::*;

/// Where this VM's cookie file is, for the guest's `auth` and the host alike.
#[derive(Default)]
pub(crate) struct CookieHome {
    home: Option<OsString>,
    xdg_config: Option<OsString>,
}

impl CookieHome {
    /// As `auth:read_cookie/0` looks: the one value of a single `-home` flag,
    /// then `filename:basedir(user_config, _)` in the guest's environment.
    pub(super) fn of_guest(guest: &GuestArgs, environment: &EnvStore) -> Self {
        let mut homes = guest.groups("home");
        let home = match (homes.next(), homes.next()) {
            (Some([home]), None) => Some(home.as_os_str().to_owned()),
            _ => None,
        };
        let variable = |name: &str| environment.get(name).filter(|value| !value.is_empty());
        let xdg_config = variable("XDG_CONFIG_HOME")
            .or_else(|| Some(Path::new(&variable("HOME")?).join(".config").into()));
        Self { home, xdg_config }
    }

    /// The cookie file's content, under the rules `auth` applies to it.
    fn read(&self) -> Result<erly_epmd::cookie::Cookie, erly_epmd::cookie::CookieError> {
        erly_epmd::cookie::read_default_with(self.home.as_deref(), self.xdg_config.as_deref())
    }

    /// Whether a missing cookie file selects the empty cookie, and it is missing.
    pub(super) fn uses_empty_cookie(&self, mode: CookieMode) -> bool {
        mode == CookieMode::WarnIfMissing && self.read().is_err_and(|error| is_absent(&error))
    }

    /// Whether other users can access the cookie file, which `auth` refuses.
    #[cfg(feature = "distribution")]
    pub(super) fn is_shared(&self) -> bool {
        matches!(
            self.read(),
            Err(erly_epmd::cookie::CookieError::BadPermissions { .. })
        )
    }
}

/// Whether the search found no cookie file or had nowhere to look for one.
/// Both leave the file missing, so the missing-cookie policy decides.
fn is_absent(error: &erly_epmd::cookie::CookieError) -> bool {
    use erly_epmd::cookie::CookieError;
    matches!(error, CookieError::NotFound | CookieError::NoHomeAndNoXdg)
}

/// Resolve the cookie when `~/.erlang.cookie` is missing, according to the
/// configured [`CookieMode`].
#[cfg(feature = "distribution")]
fn resolve_missing_cookie(mode: CookieMode, home: &CookieHome) -> Result<String, DaemonError> {
    match mode {
        CookieMode::AutoMint => {
            let c = erly_epmd::cookie::ensure_default_with(
                home.home.as_deref(),
                home.xdg_config.as_deref(),
            )
            .map_err(|e| {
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
fn resolve_bad_perm_cookie(
    mode: u32,
    cookie_mode: CookieMode,
    home: &CookieHome,
) -> Result<String, DaemonError> {
    let read = || {
        erly_epmd::cookie::read_default_ignore_perms_with(
            home.home.as_deref(),
            home.xdg_config.as_deref(),
        )
    };
    // Unreachable in practice for this caller: `CookieError::BadPermissions`
    // is only produced by the Unix-gated mode check in `erly_epmd`, and this
    // helper is only invoked for that error. The fallback keeps the non-Unix
    // build compiling; it simply reads the cookie without permission checks.
    #[cfg(not(unix))]
    {
        let _ = mode;
        let _ = cookie_mode;
        return read()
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
            read()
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

/// Read the cookie file the configuration selected, if it selected one.
///
/// `[node] cookie_file` must be readable and owner-only. `releases/COOKIE` may
/// be absent, which leaves OTP's home-directory search in charge; Mix writes it
/// with ordinary permissions, so only its content is checked. No diagnostic
/// repeats file content.
pub(super) fn read_selected_cookie(
    resolved: &mut ResolvedDreamConfig,
    manifest_dir: &Path,
) -> Result<(), DaemonError> {
    use erly_epmd::cookie::CookieError;

    let cookie = match &resolved.effective.cookie_source {
        CookieSource::CookieFile => {
            let configured = resolved
                .effective
                .cookie_file
                .as_deref()
                .unwrap_or(Path::new(""));
            let path = resolved.anchor_path("node.cookie_file", configured, manifest_dir);
            let cookie = erly_epmd::cookie::read_from_path(&path).map_err(|error| {
                let problem = match error {
                    CookieError::NotFound => "the file does not exist".to_owned(),
                    CookieError::Io { source } => format!("cannot read the file: {source}"),
                    CookieError::NotRegularFile { .. } => "it is not a regular file".to_owned(),
                    CookieError::BadPermissions { mode } => format!(
                        "other users can access it (mode {mode:#o}); fix with: chmod 0600 <file>"
                    ),
                    CookieError::EmptyCookie => "the file is empty".to_owned(),
                    _ => "the content is not a valid cookie (redacted)".to_owned(),
                };
                DaemonError::usage(format!("[node] cookie_file {}: {problem}", path.display()))
            })?;
            Some(cookie.as_atom().as_str().to_owned())
        }
        CookieSource::ReleaseFile(path) => {
            let failed = |problem: &dyn std::fmt::Display| {
                DaemonError::usage(format!("release cookie {}: {problem}", path.display()))
            };
            match std::fs::read(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(failed(&format_args!("cannot read the file: {error}"))),
                Ok(bytes) => {
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|_| failed(&"the content is not UTF-8 (redacted)"))?
                        .trim();
                    if text.is_empty() {
                        return Err(failed(&"the file is empty"));
                    }
                    Some(text.to_owned())
                }
            }
        }
        _ => return Ok(()),
    };
    resolved.set_cookie_from_file(cookie);
    Ok(())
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
///
/// `EpmdMode::None` registers with no EPMD, so a caller never asks for a lease
/// then (`erl_epmd` is left out of `net_sup`); it is refused here rather than
/// mapped to a connection to an external EPMD.
#[cfg(feature = "distribution")]
pub(super) async fn acquire_epmd(
    mode: EpmdMode,
    epmd_addr: SocketAddr,
) -> Result<EpmdLease, DaemonError> {
    let strategy = match mode {
        EpmdMode::Auto => EpmdStrategy::Auto,
        EpmdMode::Embedded => EpmdStrategy::Embedded,
        EpmdMode::Private => EpmdStrategy::Private,
        EpmdMode::External => EpmdStrategy::External,
        EpmdMode::None => {
            return Err(DaemonError::usage(
                "epmd_mode \"none\" starts no EPMD, so distribution cannot register with one",
            ));
        }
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
        .map_err(|error| DaemonError::load(format!("could not run the -epmd command: {error}")))
}

/// Resolve the cookie used by one statically named configured node.
#[cfg(feature = "distribution")]
pub(super) fn resolve_configured_cookie(
    config: &VmConfig,
    home: &CookieHome,
) -> Result<String, DaemonError> {
    let cookie = match config.cookie.clone() {
        Some(explicit) => explicit,
        None => match home.read() {
            Ok(cookie) => {
                // The search may have taken the home path or the XDG path,
                // so the note names no path.
                daemon_note!("dreamvm daemon: using the Erlang cookie file");
                cookie.as_atom().as_str().to_owned()
            }
            Err(error) if is_absent(&error) => {
                resolve_missing_cookie(config.security.cookie_mode, home)?
            }
            Err(erly_epmd::cookie::CookieError::BadPermissions { mode }) => {
                resolve_bad_perm_cookie(mode, config.security.cookie_mode, home)?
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

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use dreamvm_host_runtime::config::{
        LaunchContext, ReleaseConfigDefaults, UnifiedDreamToml, UnifiedResolveInputs,
        resolve_launch, resolve_unified,
    };

    use super::*;

    fn write(path: &Path, bytes: &[u8], mode: u32) {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(feature = "distribution")]
    #[tokio::test]
    async fn epmd_mode_none_is_never_an_external_epmd() {
        // An external EPMD would be dialed at this address; `None` is refused instead.
        let addr = SocketAddr::from(([127, 0, 0, 1], 1));
        let error = acquire_epmd(EpmdMode::None, addr).await.err().unwrap();
        assert!(error.to_string().contains("no EPMD"), "{error}");
    }

    #[test]
    fn a_configured_cookie_file_is_read_or_refused_without_showing_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        let read = || {
            let toml = UnifiedDreamToml::parse("[node]\ncookie_file = \"secret\"\n").unwrap();
            let mut resolved = resolve_unified(&UnifiedResolveInputs {
                base_file: Some(toml),
                ..Default::default()
            })
            .unwrap();
            read_selected_cookie(&mut resolved, dir.path())
                .map(|()| resolved.effective.cookie)
                .map_err(|error| format!("{error} {error:?}"))
        };
        assert!(read().unwrap_err().contains("does not exist"));
        write(&path, b"hunter2\n", 0o600);
        assert_eq!(read().unwrap().as_deref(), Some("hunter2"));
        for (bytes, mode) in [
            (&b"hunter2"[..], 0o644),
            (b"", 0o600),
            (b"hunter2\xff", 0o600),
        ] {
            std::fs::remove_file(&path).unwrap();
            write(&path, bytes, mode);
            let error = read().unwrap_err();
            assert!(error.contains("cookie_file"), "{error}");
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn only_a_missing_release_cookie_falls_through_to_the_home_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("COOKIE");
        let read = || {
            let release = LaunchContext {
                release: Some(ReleaseConfigDefaults {
                    cookie_path: path.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut resolved = resolve_launch(&UnifiedResolveInputs::default(), &release).unwrap();
            read_selected_cookie(&mut resolved, dir.path())
                .map(|()| (resolved.effective.cookie, resolved.effective.cookie_source))
                .map_err(|error| format!("{error} {error:?}"))
        };
        assert_eq!(read().unwrap(), (None, CookieSource::HomeFile));
        write(&path, b"hunter2\n", 0o644);
        assert_eq!(read().unwrap().0.as_deref(), Some("hunter2"));
        for bytes in [&b"\n"[..], b"hunter2\xff"] {
            write(&path, bytes, 0o644);
            let error = read().unwrap_err();
            assert!(!error.contains("hunter2"), "{error}");
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(read().unwrap_err().contains("cannot read the file"));
    }

    fn guest_with_flags(flags: Vec<super::super::guest_args::GuestFlag>) -> GuestArgs {
        GuestArgs {
            flags,
            ..GuestArgs::default()
        }
    }

    fn environment(pairs: &[(&str, &Path)]) -> EnvStore {
        EnvStore::from_pairs(pairs.iter().map(|(name, value)| (*name, value.as_os_str())))
    }

    /// `auth:read_cookie/0` searches the one `-home` value; the host's own
    /// `HOME` is not consulted, and a second `-home` leaves only the XDG file.
    #[test]
    fn the_guests_single_home_flag_locates_the_cookie_file() {
        use super::super::guest_args::guest_flag;

        let boot_home = tempfile::tempdir().unwrap();
        let other_home = tempfile::tempdir().unwrap();
        write(
            &boot_home.path().join(".erlang.cookie"),
            b"boot-home\n",
            0o600,
        );
        write(
            &other_home.path().join(".erlang.cookie"),
            b"env-home\n",
            0o600,
        );
        let env = environment(&[("HOME", other_home.path())]);
        let read = |guest: &GuestArgs| {
            CookieHome::of_guest(guest, &env)
                .read()
                .map(|cookie| cookie.as_atom().as_str().to_owned())
        };

        let one = guest_with_flags(vec![guest_flag("-home", [boot_home.path()])]);
        assert_eq!(read(&one).unwrap(), "boot-home");
        let two = guest_with_flags(vec![
            guest_flag("-home", [boot_home.path()]),
            guest_flag("-home", [other_home.path()]),
        ]);
        assert!(matches!(
            read(&two),
            Err(erly_epmd::cookie::CookieError::NotFound)
        ));
    }

    #[cfg(feature = "distribution")]
    fn config_with(mode: CookieMode) -> VmConfig {
        let mut config = VmConfig::default();
        config.security.cookie_mode = mode;
        config
    }

    /// With no `-home` and no `HOME`, the cookie file has no location at all.
    /// That is a missing file, so the missing-cookie policy decides.
    #[cfg(feature = "distribution")]
    #[test]
    fn a_cookie_file_without_any_location_follows_the_missing_cookie_policy() {
        let nowhere = CookieHome::of_guest(&GuestArgs::default(), &environment(&[]));
        assert!(nowhere.uses_empty_cookie(CookieMode::WarnIfMissing));
        assert!(!nowhere.uses_empty_cookie(CookieMode::FailIfMissing));

        let cookie = |mode| resolve_configured_cookie(&config_with(mode), &nowhere);
        assert_eq!(cookie(CookieMode::WarnIfMissing).unwrap(), "");
        let refused = cookie(CookieMode::FailIfMissing).unwrap_err().to_string();
        assert!(refused.contains("fail-if-missing"), "{refused}");
        // Nowhere to create the file either.
        assert!(cookie(CookieMode::AutoMint).is_err());
    }
}
