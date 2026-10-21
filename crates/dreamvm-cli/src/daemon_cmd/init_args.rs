//! Boot flags, host qualification, deferred remote shells and init arguments.

use super::*;

/// The `-user` value a `peer` child carries, and the one custom user DREAM
/// starts in place of `user_sup`. See [`defers_custom_user_start`].
pub(super) const PEER_USER_MODULE: &str = "peer";

/// KA-5 / CB-Gleam: prepend `-boot no_dot_erlang` to a scripting-mode `erl`
/// invocation that would otherwise run with no boot script and thus no live
/// `application_controller`.
///
/// OTP's `erl` always boots from a `.boot` script (`start.boot` by default),
/// which starts `kernel` and registers the real `application_controller`
/// gen_server. A scripted run (`-eval Expr`, `-run M F`, `-s M F`) therefore
/// has a live AC -- so `application:ensure_all_started/1`,
/// `application:get_env/2,3`, and `sys:get_state(application_controller)` all
/// answer. DREAM's lazy-load path has no boot script and never starts AC, so
/// the same scripted run wedges on `gen_server:call(application_controller, ...)`
/// with `{noproc, ...}`. Matching OTP means injecting a boot script for these
/// invocations.
///
/// `no_dot_erlang` is chosen (over `start`/`start_clean`) because it starts
/// kernel + AC *without* evaluating `.erlang` -- the correct behaviour for a
/// scripting-mode run, and the same boot the Elixir family already uses.
///
/// The injection is suppressed when a boot script is already in play, by EITHER
/// route:
///   - an explicit `-boot <value>` inside the `erl_flags` token stream
///     (e.g. Gleam's escript form `-boot start_clean -run escript start`), or
///   - `clap_boot_present`, the `--boot FILE` clap flag the `dreamvm daemon` /
///     `dreamvm erl` subcommands parse into `DaemonArgs::boot` separately from the
///     trailing `erl_flags`.
///
/// Both the basename-`erl` launcher and the `dreamvm erl` subcommand call this so
/// the real AC boots identically on every scripted
/// `erl` path -- the asymmetry KA-5 closed was the subcommand bypassing it.
///
/// # Why `-user peer` is a second trigger
///
/// `peer:command_line/2` (`lib/stdlib/src/peer.erl`) assembles
/// `NameArg ++ CmdOpts ++ ["-detached", "-peer_detached", "-user", "peer",
/// "-origin", Base64]` and never a scripting flag, so nothing in a peer child's
/// argv used to ask for a boot script. The child came up with no
/// `application_controller` and no `kernel_sup` -- no `rex`, no `inet_db`, no
/// `logger`, no `global_group` -- and every distributed corpus suite was
/// measuring its peer's boot rather than its own subject. OTP's `erl` boots a
/// `.boot` script unconditionally, so an OTP peer always has `kernel`.
///
/// This trigger is `-user peer` rather than `-user` in general because a
/// booting `kernel` brings `user_sup` with it, and `user_sup` applying
/// `<Mod>:start/0` is a SECOND application on top of DREAM's own
/// (`start_custom_user_process`). `peer` is the module DREAM keeps `user_sup`
/// away from (see [`defers_custom_user_start`]); the other custom-user
/// launchers -- the Elixir family -- pass `-boot no_dot_erlang` themselves, so
/// they never reach this branch and their start ordering is left alone.
pub(crate) fn inject_scripted_boot(erl_flags: Vec<String>, clap_boot_present: bool) -> Vec<String> {
    let already_booted = clap_boot_present || extract_boot_flag(&erl_flags).is_some();
    let needs_kernel =
        erl_flags_has_eval_or_run(&erl_flags) || erl_flags_have_peer_user(&erl_flags);
    if !already_booted && needs_kernel {
        let mut with_boot = vec!["-boot".to_string(), "no_dot_erlang".to_string()];
        with_boot.extend(erl_flags);
        with_boot
    } else {
        erl_flags
    }
}

/// Return the value of the last `-boot <value>` flag in the token stream, or
/// `None` when no `-boot` appears. Scanning stops at `-extra`: tokens after it
/// are plain arguments, not flags (`init.erl::parse_boot_args/1`). The last
/// occurrence wins, matching OTP's single-boot-script rule.
pub(crate) fn extract_boot_flag(tokens: &[String]) -> Option<String> {
    let mut value = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot" => {
                value = tokens.get(i + 1).cloned();
                i += 2;
            }
            _ => i += 1,
        }
    }
    value
}

/// Return the value of the last `-root <dir>` flag in the token stream, or
/// `None` when no `-root` appears. Scanning stops at `-extra` / `++S`: tokens
/// after it are plain arguments, not flags (`init.erl::parse_boot_args/1`).
/// The last occurrence wins, matching stock `erl -root <dir>` semantics.
pub(crate) fn extract_root_flag(tokens: &[String]) -> Option<&str> {
    let mut value = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-root" => {
                value = tokens.get(i + 1).map(|s| s.as_str());
                i += 2;
            }
            _ => i += 1,
        }
    }
    value
}

/// Collect every `-boot_var Var Dir` binding in the token stream as a flat
/// `[Var, Dir, Var, Dir, ...]` list (the same shape clap's `--boot-var`
/// `num_args = 2` `Append` produces, so both paths feed `run_boot_script`
/// identically). Scanning stops at `-extra` (post-`-extra` tokens are plain
/// args, not flags). An incomplete trailing `-boot_var` with no value is
/// dropped.
///
/// OTP reference: `erts/preloaded/src/init.erl::get_boot_vars/2` folds each
/// `-boot_var Var Dir` into the boot-var map consulted by `fix_path/2`.
pub(crate) fn extract_boot_var_flags(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-extra" | "++S" => break,
            "-boot_var" => {
                if let (Some(var), Some(dir)) = (tokens.get(i + 1), tokens.get(i + 2)) {
                    out.push(var.clone());
                    out.push(dir.clone());
                }
                i += 3;
            }
            _ => i += 1,
        }
    }
    out
}

/// CB-0: resolve a `-boot` value to a concrete `.boot` file path, mirroring
/// OTP's `init.erl::get_boot/2` resolution so a *named* boot
/// (`-boot start_clean`, `-boot no_dot_erlang`) finds the `.boot` file in the
/// install layout the way the real emulator does. The Class-A launchers
/// (`erlc`, `escript`, `dialyzer`, `typer`) all pass `-boot` by basename and
/// rely on this.
///
/// OTP reference (`erts/preloaded/src/init.erl::get_boot/2`):
///
/// ```erlang
/// BootFile = case BootFile0 of
///     "$ROOT/" ++ BootFile1 -> Root ++ "/bin/" ++ BootFile1 ++ ".boot";
///     _ -> BootFile0 ++ ".boot"
/// end,
/// case get_boot(BootFile) of                 % try as-given (+ ".boot")
///     {ok, CmdList} -> CmdList;
///     not_found ->                            % fall back to $ROOT/bin
///         BootF = Root ++ "/bin/" ++ BootFile,
///         ...
/// ```
///
/// So the resolution order for a value `V` is:
///   1. `$ROOT/`-prefixed: rewrite to `<root>/bin/<rest>.boot`.
///   2. `<V>.boot` relative to the current working directory (the as-given
///      case -- an explicit relative/absolute name).
///   3. `<root>/bin/<V>.boot` (the named-boot fallback OTP ships
///      `start`/`start_clean`/`no_dot_erlang`/`start_sasl` under).
///
/// `otp` selects where `$ROOT`-relative and named boots resolve: an on-disk
/// install (today's behaviour) or the embedded set (a virtual
/// `<EMBEDDED_OTP_ROOT>/bin/<name>.boot` path, whose bytes
/// [`run_boot_script`] reads from the in-memory blob).
///
/// An explicit existing `.boot` path (`--boot /path/to/start.boot`) short-
/// circuits at step 2 unchanged, preserving the prior `--boot FILE` behaviour.
pub(super) fn resolve_boot_value(value: &str, otp: &OtpSource) -> Option<PathBuf> {
    // Case 1: explicit "$ROOT/<rest>" -> <root>/bin/<rest>.boot.
    if let Some(rest) = value.strip_prefix("$ROOT/") {
        return resolve_named_boot(rest, otp);
    }

    // Case 2: as-given. Append ".boot" unless the value already carries it,
    // and accept it if it exists relative to the CWD (or as an absolute path).
    let as_given = if value.ends_with(".boot") {
        PathBuf::from(value)
    } else {
        PathBuf::from(format!("{value}.boot"))
    };
    if as_given.is_file() {
        return Some(as_given);
    }

    // Case 3: named-boot fallback under <root>/bin. OTP appends ".boot" to the
    // (already-".boot"-stripped) name; we strip a trailing ".boot" first so a
    // value of either form resolves identically.
    let base = value.strip_suffix(".boot").unwrap_or(value);
    resolve_named_boot(base, otp)
}

/// Resolve a named boot (`no_dot_erlang`, `start_clean`, ...) to a concrete
/// `.boot` path under `<root>/bin`, for either OTP source.
///
/// For an on-disk root the path is checked against the filesystem. For the
/// embedded set the path is a *virtual* `<EMBEDDED_OTP_ROOT>/bin/<name>.boot`,
/// accepted only when the embedded blob actually carries that boot file; the
/// virtual `bin/` parent lets `derive_boot_root_dir` infer `$ROOT` so the boot
/// script's `{path, ["$ROOT/lib/..."]}` directives expand to the embedded lib
/// ebins. `base` may be ".boot"-suffixed or not.
pub(super) fn resolve_named_boot(base: &str, otp: &OtpSource) -> Option<PathBuf> {
    let base = base.strip_suffix(".boot").unwrap_or(base);
    let rel = format!("bin/{base}.boot");
    match otp {
        OtpSource::OnDisk(root) => {
            let candidate = root.join(&rel);
            candidate.is_file().then_some(candidate)
        }
        OtpSource::Embedded(embedded) => {
            let virtual_path = Path::new(dreamvm_code_server::EMBEDDED_OTP_ROOT).join(&rel);
            embedded
                .read_file(&virtual_path)
                .is_some()
                .then_some(virtual_path)
        }
    }
}

/// Plumb the parsed `--vm-args` file + inline `-flag value` tokens into the
/// scheduler so the `init:get_argument/1` dispatch intercept (dreamvm-interp)
/// can answer real flags rather than OTP's "flag not set" `error` for every
/// key. Same sources `configure_code_path` reads -- we parse them once per
/// boot but the cost is negligible (a few-line `vm.args` file plus an argv
/// re-shape) and keeps the two surfaces (code path + init args) in lockstep.
///
/// The flag name is stored with its leading `-`/`+` stripped so the lookup
/// key matches OTP's `init:get_argument(progname)` shape.
///
/// ## Synthesised `-progname`
///
/// `-progname` is **always injected** (from `std::env::current_exe()`, with a
/// "dreamvm" fallback) unless the operator already supplied it via `--vm-args`
/// or the trailing `erl_flags`. OTP's `erlexec` always adds `-progname
/// <path>` before any user flags; without it, `init:get_argument(progname)`
/// returns `error` and `peer.erl::exec/0` falls through to `default_erts()`
/// which tries to spawn a child via `erlexec` (which does not exist in a
/// DREAM deployment).
///
/// Reference: `erts/etc/common/erlexec.c::setup` (the `add_Eargs("-progname")`
/// block) and `lib/stdlib/src/peer.erl::exec/0`.
///
/// ## `-heart`
///
/// `-heart` is forwarded to `init_args` on Unix. OTP's
/// `heart.erl::check_start_heart/0` reads `init:get_argument(heart)` at
/// startup and, when the flag is present, runs
/// `open_port({spawn, "heart -pid <ospid> ..."}, [{packet, 2}])`. DREAM ships
/// that program as a compatibility entry on the VM-owned `PATH`, so the real
/// `heart.beam` starts, beats a real watchdog, and that watchdog executes
/// `HEART_COMMAND` if the beats stop.
///
/// Off Unix the flag is withheld. `heart` reboots by signalling the VM and
/// running a shell command, neither of which DREAM implements there, so
/// `check_start_heart` throws `no_heart` and OTP takes its "not configured"
/// path rather than registering a watchdog that cannot watch.
///
/// B-DIST: resolve the host part for qualifying a bare `-sname`/`-name` node
/// name into the `name@host` form the native `DreamNode` requires.
///
/// OTP's `net_kernel` qualifies a short `-sname` name with the local *short*
/// hostname and a long `-name` name with the host's *fully-qualified* domain
/// name, both derived from `inet:gethostname/0` (`gethostname(2)`) plus, for
/// long names, the resolver's domain (`lib/kernel/src/net_kernel.erl` /
/// `inet_config`). DREAM mirrors the short-name case exactly; the long-name
/// case uses the full kernel hostname (no `inet`-driver resolver is wired in
/// the native dist path, so the box's `/proc` hostname is the resolvable
/// identity). The short-name case truncates that value at the first dot,
/// matching `inet_config:set_hostname/1`.
///
/// Source precedence for the hostname (each matching the short-name case):
/// 1. `/proc/sys/kernel/hostname` -- the Linux kernel's live hostname, exactly
///    what `gethostname(2)` (and thus `inet:gethostname/0`) returns.
/// 2. `$HOSTNAME` -- the shell-exported fallback when `/proc` is unreadable.
/// 3. `"localhost"` -- a last-resort sentinel so a node always gets a valid
///    `name@host` rather than failing to start.
///
/// The leading whitespace/newline `/proc` appends is trimmed.
/// The host part for a bare node name, or the error OTP refuses it with.
///
/// `net_kernel:create_hostpart/2` builds this from `inet_db:gethostname()` and,
/// under long names, `inet_db:res_option(domain)`. DREAM has to answer before
/// the VM exists -- the native `DreamNode` is constructed with a fully
/// qualified name -- so the resolver view comes from
/// `dreamvm_bif_inet::resolver_identity`, which replicates `inet_config`'s own
/// derivation (hostname split, `resolv.conf`'s `domain` line, then the Linux
/// canonical-name recovery) from the same inputs and the same
/// `ERL_INET_ETC_DIR` override.
///
/// The rules themselves live in `dreamvm-config` beside the explicit-host
/// clauses of the same OTP function, so both halves of `create_hostpart/2` stay
/// together.
///
/// `"localhost"` remains the last-resort hostname for a box whose kernel
/// hostname is unreadable, matching what this path has always done; it does not
/// invent a domain, so the long arm still refuses there exactly as OTP does.
pub(super) fn host_part_for_bare_name(
    mode: NodeNameMode,
) -> Result<String, dreamvm_config::BareNameHostError> {
    let identity = dreamvm_bif_inet::resolver_identity();
    let hostname = shell_hostname_fallback(identity.hostname);
    dreamvm_config::bare_name_host_part(&hostname, &identity.domain, mode)
}

/// `$HOSTNAME` then `"localhost"`, for a box whose kernel hostname is
/// unreadable. `inet_config` has no such fallback -- it takes `"nohost"` and
/// refuses -- but DREAM has always preferred naming the node over failing to
/// start, and a hostname this path invents is still subject to the long arm's
/// domain requirement.
pub(super) fn shell_hostname_fallback(hostname: String) -> String {
    let shell = std::env::var_os("HOSTNAME")
        .map(|hostname| hostname.to_string_lossy().trim().to_string())
        .filter(|hostname| !hostname.is_empty());
    hostname_or_fallback(hostname, shell)
}

/// The pure half of [`shell_hostname_fallback`], so the precedence is testable
/// without mutating the process environment.
///
/// `$HOSTNAME` is shortened at the first dot the way `inet_db:gethostname/0`
/// reports the kernel hostname, because that variable commonly carries an FQDN
/// and the long arm appends the resolver domain to whatever it is given.
pub(super) fn hostname_or_fallback(hostname: String, shell_hostname: Option<String>) -> String {
    if !hostname.is_empty() && hostname != "nohost" {
        return hostname;
    }
    shell_hostname
        .map(|hostname| match hostname.split_once('.') {
            Some((short, _)) => short.to_owned(),
            None => hostname,
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

/// The infallible host part used to qualify a REMSH TARGET and the runtime
/// `net_kernel:start/1` name, neither of which is this node's own boot-time
/// name and neither of which OTP refuses through `create_hostpart/2`.
///
/// A long-name box with no resolver domain has no qualified host to offer, so
/// this keeps the bare hostname there rather than failing a remote-shell
/// address the operator can always spell out in full.
pub(super) fn local_hostname_for_node(mode: NodeNameMode) -> String {
    let identity = dreamvm_bif_inet::resolver_identity();
    let hostname = shell_hostname_fallback(identity.hostname);
    let host_part = dreamvm_config::bare_name_host_part(&hostname, &identity.domain, mode);
    host_part.unwrap_or(hostname)
}

/// A remote-shell startup retained until its original transport can progress.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DeferredRemoteShell {
    Erlang(String),
    Iex(String),
}

/// Whether the effective Erlang arguments request an interactive remote shell.
///
/// This pre-scan lets the daemon reserve native distribution before
/// `configure_init_args` runs even when no explicit `-name`/`-sname` was given.
/// `configure_init_args` remains the authority on whether shell-control flags
/// permit deferral; this only answers whether a `-remsh TARGET` candidate exists.
pub(super) fn has_erl_remsh_arg(
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
) -> Result<bool, DaemonError> {
    if !args.shell {
        return Ok(false);
    }

    let is_remsh = |flag: &erly_config::VmFlag| {
        flag.name.trim_start_matches(['-', '+']) == "remsh" && !flag.args.is_empty()
    };

    if let Some(loaded) = &args.loaded_vm_args {
        if loaded.flags.iter().any(is_remsh) {
            return Ok(true);
        }
    } else if let Some(path) = effective_vm_args
        && read_vm_args(path)?.flags.iter().any(is_remsh)
    {
        return Ok(true);
    }

    if let Some(parsed) = &args.parsed_erl_flags {
        return Ok(parsed.flags.iter().any(is_remsh));
    }

    Ok(erl_flags_to_vm_args(&args.erl_flags)
        .flags
        .iter()
        .any(is_remsh))
}

/// The name DREAM was invoked as, for `init:get_argument(progname)`.
///
/// `argv[0]`'s basename, matching OTP's launcher exactly: `erl.src.src` exports
/// `PROGNAME="${0##*/}"`, and `erlexec.c` falls back to the literal `"erl"`.
///
/// Deliberately NOT `std::env::current_exe()`, which resolves symlinks. DREAM
/// ships multi-call `erl` / `erlc` / `escript` / `elixir` / `mix` entries that
/// dispatch on `argv[0]`, so resolving the link would report `dreamvm` for
/// every one of them and lose the distinction OTP's own rule preserves.
pub(super) fn invoked_program_name() -> String {
    // `erlexec.c::get_parameters` reads PROGNAME from the environment before
    // anything else; the `erl` script is simply what usually exports it. Any
    // launcher can therefore name the program, and honouring it here is what
    // lets a wrapper present itself the way OTP's own wrappers do.
    if let Some(name) = std::env::var_os("PROGNAME") {
        let name = name.to_string_lossy().into_owned();
        if !name.is_empty() {
            return name;
        }
    }
    std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "dreamvm".to_owned())
}

pub(super) fn configure_init_args(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    effective_vm_args: Option<&Path>,
    native_dist_owns: bool,
    node_name_mode: Option<NodeNameMode>,
    loaded_sys_config: Option<&[LoadedSysConfig]>,
) -> Result<(Option<DeferredRemoteShell>, bool), DaemonError> {
    let mut heart_seen = false;
    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();

    // The public flags also select OTP's resolver and net_sup. Its original
    // native child claims the already-bound transport through the start queue.
    // Plain arguments from `-extra` occurrences, accumulated in source order.
    //
    // OTP semantics (`init.erl:parse_boot_args/1`): when `-extra` is
    // encountered, all remaining tokens (from that occurrence onward) become
    // plain args. Multiple `-extra` occurrences accumulate their tokens in
    // order (init.erl docs :115-139). DREAM mirrors this: each `-extra`
    // flag's `args` vector is appended to `plain_args`; the flag itself is
    // NOT placed into `pairs` (it is not a named argument -- `init.erl:824`
    // shows it maps to `Args`, not `Flags`).
    let mut plain_args: Vec<String> = Vec::new();

    let parsed_file = if let Some(loaded) = &args.loaded_vm_args {
        Some(loaded.clone())
    } else if let Some(path) = effective_vm_args {
        Some(read_vm_args(path)?)
    } else {
        None
    };
    if let Some(parsed) = &parsed_file {
        for flag in &parsed.flags {
            if flag.name == "-heart" {
                heart_seen = true;
                if cfg!(unix) {
                    pairs.push((flag.name.clone(), flag.args.clone()));
                }
            } else if flag.name == "-extra" {
                plain_args.extend(flag.args.iter().cloned());
            } else {
                pairs.push((flag.name.clone(), flag.args.clone()));
            }
        }
    }
    let erl_flags = if let Some(parsed) = &args.parsed_erl_flags {
        Some(parsed.clone())
    } else if !args.erl_flags.is_empty() {
        Some(erl_flags_to_vm_args(&args.erl_flags))
    } else {
        None
    };
    if let Some(parsed) = &erl_flags {
        for flag in &parsed.flags {
            if flag.name == "-heart" {
                heart_seen = true;
                if cfg!(unix) {
                    pairs.push((flag.name.clone(), flag.args.clone()));
                }
            } else if flag.name == "-extra" {
                plain_args.extend(flag.args.iter().cloned());
            } else {
                let name = if flag.name == "++S" {
                    "-S".to_owned()
                } else {
                    flag.name.clone()
                };
                pairs.push((name, flag.args.clone()));
            }
        }
    }

    // The watchdog is a Unix capability. Off Unix the flag is withheld, and an
    // operator who asked for auto-restart must be told they did not get it.
    if heart_seen && !cfg!(unix) {
        tracing::warn!(
            "-heart flag received; the heart watchdog is only supported on Unix, so \
             auto-restart is disabled for this session. Use the platform's own service \
             restart policy instead."
        );
    }

    // Forward `RELEASE_*` env vars as init_args flags so OTP and user code can
    // read them via `init:get_argument(release_vsn)` etc.  mix/Elixir release
    // boot scripts export these before starting the node; they are part of the
    // standard OTP release environment contract.  The flag name is stored
    // without a leading `-` to match OTP's `init.erl get_argument/1` convention
    // (OTP stores flags as atoms without the dash -- `init.erl:391`).
    let release_vars: &[(&str, &str)] = &[
        ("RELEASE_VSN", "-release_vsn"),
        ("RELEASE_ROOT", "-release_root"),
        ("RELEASE_TMP", "-release_tmp"),
        ("RELEASE_PROG", "-release_prog"),
        ("RELEASE_COMMAND", "-release_command"),
        ("RELEASE_DISTRIBUTION", "-release_distribution"),
        ("RELEASE_NODE", "-release_node"),
    ];
    for (env_var, flag_name) in release_vars {
        if let Ok(val) = std::env::var(env_var)
            && !val.is_empty()
        {
            pairs.push((flag_name.to_string(), vec![val]));
        }
    }

    // Synthesise `-progname <path>` when the operator has not already supplied
    // it via vm.args / erl_flags. OTP's erlexec always injects this flag before
    // any user flags (`erlexec.c::setup`, line ~1156); without it,
    // `init:get_argument(progname)` returns the atom `error` and peer.erl falls
    // through to `default_erts()` (spawning a child via `erlexec` that does not
    // exist in a DREAM deployment).
    //
    // The value is the BASENAME of the running binary, not its path. OTP's
    // launcher is explicit about this: `erts/etc/unix/erl.src.src` exports
    // `PROGNAME="${0##*/}"`, and `erlexec.c` falls back to the literal `"erl"`
    // (`DEFAULT_PROGNAME`) when the variable is unset -- so `progname` is a
    // program *name* on every OTP path, never a filesystem path.
    //
    // DREAM used to pass the absolute `current_exe()` here, which broke any
    // consumer that compares the value rather than merely executing it.
    // `argparse:format_help/2` drops the leading command-path element only
    // when it equals `progname`, so an absolute path made it descend into a
    // command named after the launcher and raise `{badkey, "erl"}` where OTP
    // rendered usage text. `peer.erl` is unaffected: `exec/0` resolves the
    // value through `os:find_executable/1`, which is a PATH lookup for a bare
    // name and the identity for a path -- a name is what it was written for.
    //
    // If `current_exe()` fails (rare, platform-dependent), fall back to
    // "dreamvm", the same shape as OTP's own `DEFAULT_PROGNAME` sentinel.
    //
    // OTP reference: `erts/etc/common/erlexec.c::setup` (add_Eargs("-progname")
    // followed by add_Eargs(progname)); `erts/etc/unix/erl.src.src`;
    // `lib/stdlib/src/peer.erl::exec/0` for how `{ok, [[Prog]]}` is consumed.
    let progname_already_set = pairs
        .iter()
        .any(|(name, _)| name == "-progname" || name == "progname");
    if !progname_already_set {
        pairs.insert(0, ("-progname".to_string(), vec![invoked_program_name()]));
    }

    // Synthesise `-home <$HOME>` when the operator has not already supplied it.
    // OTP's erlexec always injects `-home` from the `HOME` environment variable
    // before any user flags (`erts/etc/common/erlexec.c::setup`, the
    // `add_Eargs("-home")` / `get_home()` block). Tools read it back via
    // `init:get_argument(home)`: rebar3's `rebar_dir:home_dir/0` does
    // `{ok, [[Home]]} = init:get_argument(home)` (a hard match), so without the
    // flag the call `badmatch`es on `error` and rebar3 aborts during
    // `init_config/0`. `filename:basedir/2` and `c:erlangrc/0` read it too.
    // Absent `HOME`, OTP leaves `home` unset; we mirror that by injecting
    // nothing rather than a sentinel.
    let home_already_set = pairs
        .iter()
        .any(|(name, _)| name == "-home" || name == "home");
    if !home_already_set && let Some(home) = std::env::var_os("HOME") {
        pairs.insert(
            1,
            (
                "-home".to_string(),
                vec![home.to_string_lossy().into_owned()],
            ),
        );
    }

    // A remote shell cannot connect while the synchronous boot executor owns
    // the scheduler because DREAM's native distribution transport is serviced
    // by the later daemon loop. Erlang names its target in the `-remsh` init
    // argument. IEx takes a separate route: `-user elixir` calls `iex:shell/0`,
    // which reads `--remsh` from the plain arguments after `-extra`.
    //
    // Start the real user_drv in a temporary no-shell mode for either shape,
    // then hand it the appropriate shell specification once distribution is
    // ready. Other explicit user/shell-control flags retain OTP source order.
    let explicit_user_mode = pairs.iter().any(|(name, _)| {
        matches!(
            name.trim_start_matches(['-', '+']),
            "user" | "nouser" | "noshell" | "noinput" | "oldshell" | "master"
        )
    });
    let erl_remsh = (native_dist_owns && args.shell && !explicit_user_mode)
        .then(|| {
            pairs
                .iter()
                .find(|(name, _)| name.trim_start_matches(['-', '+']) == "remsh")
                .and_then(|(_, values)| values.first())
                .cloned()
        })
        .flatten()
        .map(DeferredRemoteShell::Erlang);

    let effective_user_is_elixir = pairs
        .iter()
        .rev()
        .find_map(|(name, values)| match name.trim_start_matches(['-', '+']) {
            "user" => Some(values.first().is_some_and(|value| value == "elixir")),
            "nouser" | "noshell" | "noinput" | "oldshell" | "master" => Some(false),
            _ => None,
        })
        .unwrap_or(false);
    let iex_remsh = (native_dist_owns
        && effective_user_is_elixir
        && plain_args.iter().any(|argument| argument == "+iex"))
    .then(|| {
        plain_args
            .windows(2)
            .find(|arguments| arguments[0] == "--remsh")
            .map(|arguments| arguments[1].clone())
    })
    .flatten()
    .map(DeferredRemoteShell::Iex);

    let deferred_remsh = iex_remsh.or(erl_remsh);
    if deferred_remsh.is_some() {
        // Appended last because user_sup uses last matching shell-control flag.
        pairs.push(("-noshell".to_owned(), Vec::new()));
    }

    // Keep `-user peer` away from `user_sup` for the duration of the boot
    // script: DREAM applies `peer:start/0` itself, later.
    //
    // The configured listener already exists during boot, but peer's user
    // process synchronously calls its origin while establishing its channel.
    // Defer that one user process until the existing native serving owner can
    // drive the complete origin request/reply exchange. Retain the explicit
    // receipt so the postboot path starts it once instead of replaying the
    // operator selector after user_sup has already consumed it.
    //
    // `-nouser` (not "drop the `user` entry") is the right suppressor because
    // `user_sup:check_flags/3` folds last-match-wins over
    // `init:get_arguments/0` and defaults to `{user_drv, start, []}`: dropping
    // the entry would start `user_drv`, which registers `user` and collides
    // with DREAM's start just the same. `{nouser, []}` makes `user_sup:init/1`
    // return `ignore`, leaving the name free.
    let custom_user = selected_custom_user(
        pairs
            .iter()
            .map(|(name, values)| (name.trim_start_matches(['-', '+']), values.as_slice())),
    );
    let deferred_custom_user = defers_custom_user_start(custom_user);
    if deferred_custom_user {
        pairs.push(("-nouser".to_owned(), Vec::new()));
    }

    // OTP auth:init_setcookie cancels every repeated per-node occurrence.
    // Admit these original launch flags once, before any auth child runs;
    // supervised restarts retain the canonical store rather than reseeding it.
    let mut peer_cookies = std::collections::BTreeMap::new();
    for (name, values) in &pairs {
        if name == "-setcookie"
            && let [node, cookie] = values.as_slice()
        {
            peer_cookies
                .entry(node.clone())
                .and_modify(|cookie| *cookie = None)
                .or_insert_with(|| Some(cookie.clone()));
        }
    }
    let registries = scheduler.vm_registries();
    for (node, cookie) in peer_cookies {
        if let Some(cookie) = cookie {
            let node = dreamvm_term::PersistentRoot::inline(dreamvm_term::PortableImmediate::atom(
                erly_symbols::Atom::from_utf8(node.as_bytes())
                    .map_err(|_| DaemonError::load("invalid per-node cookie key"))?,
            ));
            let cookie =
                dreamvm_term::PersistentRoot::inline(dreamvm_term::PortableImmediate::atom(
                    erly_symbols::Atom::from_utf8(cookie.as_bytes())
                        .map_err(|_| DaemonError::load("invalid per-node cookie value"))?,
                ));
            let mut cookies = registries.cookies.write().expect("cookie store poisoned");
            let existing = cookies
                .per_node
                .lookup_root(&node)
                .ok_or_else(|| DaemonError::load("cookie lookup unavailable"))?;
            if existing.is_some() {
                drop(cookies);
                drop(existing);
                continue;
            }
            let selected = match cookies.per_node.prepare_independent_put(node, cookie) {
                Ok(selected) => selected,
                Err(failure) => {
                    drop(cookies);
                    drop(failure);
                    return Err(DaemonError::load("cookie seed unavailable"));
                }
            };
            let (next, unused_pair, unused_key) = selected.into_point_parts();
            let old = std::mem::replace(&mut cookies.per_node, next);
            drop(cookies);
            drop((old, unused_pair, unused_key));
        }
    }

    let config_descriptors = loaded_sys_config
        .unwrap_or_default()
        .iter()
        .filter_map(|loaded| loaded.configfd_cache.clone());
    let init_args = dreamvm_sched::InitArgs::from_pairs(pairs)
        .with_plain_arguments(plain_args)
        .with_interactive_shell(args.shell)
        .with_node_name_mode(node_name_mode)
        .with_config_descriptors(config_descriptors);
    scheduler.set_init_args(init_args);
    Ok((deferred_remsh, deferred_custom_user))
}

/// Resolve `init:script_name/0` before BEAM code reaches a scheduler thread.
///
/// This follows the same named-boot search as [`run_boot_script`], including
/// the default `$ROOT/bin/start.boot` path when no explicit boot flag exists.
pub(super) fn seed_init_script_name(
    scheduler: &mut Scheduler,
    args: &DaemonArgs,
    bundle: &dreamvm_code_server::RuntimeBundle,
) -> Result<(), DaemonError> {
    let boot_cwd = std::env::current_dir().map_err(|error| {
        DaemonError::load(format!("cannot resolve boot working directory: {error}"))
    })?;
    let otp = resolve_otp_source(args, bundle)?;
    let explicit_root = extract_root_from_args(args);
    let installation_root = explicit_root
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("DREAM_ROOT")
                .ok()
                .filter(|root| !root.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| match &otp {
            OtpSource::OnDisk(root) => root.clone(),
            OtpSource::Embedded(archive) => archive
                .materialize_to_disk()
                .unwrap_or_else(|_| PathBuf::from(dreamvm_code_server::EMBEDDED_OTP_ROOT)),
        });
    let installation_root = if installation_root.is_absolute() {
        installation_root
    } else {
        boot_cwd.join(installation_root)
    };
    let requested = args.boot.as_deref().unwrap_or_else(|| Path::new("start"));
    let script_name = if requested.is_file() {
        requested.to_path_buf()
    } else {
        resolve_boot_value(&requested.to_string_lossy(), &otp).ok_or_else(|| {
            DaemonError::usage(format!(
                "cannot resolve init script name {:?}: no such .boot file",
                requested.display()
            ))
        })?
    };
    let script_name =
        if let Ok(rel) = script_name.strip_prefix(dreamvm_code_server::EMBEDDED_OTP_ROOT) {
            installation_root.join(rel)
        } else {
            script_name
        };

    // OTP init:script_name/0 resolves the selected path against its saved
    // boot cwd. Resolve once here, before scheduler execution can change cwd.
    let script_name = if script_name.is_absolute() {
        script_name
    } else {
        boot_cwd.join(script_name)
    };
    // filename:absname/2 removes dot components and repeated separators,
    // but retains parent components and does not resolve filesystem symlinks.
    let script_name: PathBuf = script_name.components().collect();
    let current = Arc::clone(&*scheduler.init_args());
    let updated = current
        .as_ref()
        .clone()
        .with_script_name(script_name.to_string_lossy().into_owned())
        .with_installation_root(installation_root.to_string_lossy().into_owned());
    scheduler.set_init_args(updated);
    Ok(())
}
