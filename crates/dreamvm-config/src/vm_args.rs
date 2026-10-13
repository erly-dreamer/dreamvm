//! `vm.args` projection into [`crate::CliOverrides`].
//!
//! `vm.args` is OTP's release-time argument file: the lines in it are exactly
//! the flags `erl` would otherwise take on its command line (`erl -args_file
//! vm.args`). For DREAM it is the OTP-release-compatibility front door to the
//! same VM knobs `dream.toml` and the CLI flags configure.
//!
//! Because `vm.args` is the command line, its entries feed the precedence
//! chain at the CLI rung: a `-name` in `vm.args` is as authoritative as a
//! `--name` flag. The `-pa`/`-pz` entries are projected to code-path
//! directories through the same code-server resolver; this module projects the
//! remaining VM knobs. When both an explicit CLI flag and a `vm.args` entry
//! are present, the explicit flag wins (see [`CliOverrides::merge_over`]).
//!
//! OTP's `erl` consults `vm.args` via `-args_file`; `-name`/`-sname` set the
//! node name and `-setcookie` the distribution cookie. Generic `-Name Value`
//! flags are surfaced for callers that need release-specific knobs DREAM does
//! not model as typed fields.

use erly_config::VmArgs;

use crate::{
    BootMode, BreakMode, CliOverrides, ConfigError, FilenameEncoding, NodeNameMode,
    NodeTableGcDelay, PrintableRange, SchedulerBindType, TimeWarpMode, VmFlags, WarningMap,
    substitute_env_vars,
};

const MIN_PROCESS_OR_PORT_LIMIT: u64 = 1_024;
const MAX_PROCESS_OR_PORT_LIMIT: u64 = 134_217_727;
const MAX_DIST_BUFFER_KB: u64 = (i32::MAX as u64) / 1_024;

// ---------------------------------------------------------------------------
// Recognised `+`-flag names -- the single source of truth
// ---------------------------------------------------------------------------

/// All `+`-prefixed vm.args / erl flag names that DREAM recognises.
///
/// The list mirrors the `match` arms in [`parse_vm_flags`]. It is exposed as a
/// constant so that:
///
/// - [`report_unrecognized_vm_flags`] can distinguish "unknown to DREAM" flags
///   from "known but not yet wired" ones (both end up in `parse_vm_flags`'s
///   `unknown` return, but the set here is the ground truth for recognition).
/// - Callers can consult one canonical list without duplicating knowledge.
///
/// OTP also accepts a large number of emulator flags that are silently passed
/// through (`+R`, `+T`, `+M*`, `+B`, `+Di`, `+J`, `+SP`, `+SDcpu`,
/// `+SDio`, `+IOt`, `+IOp`, etc.). Those are deliberately NOT in this set:
/// DREAM does not implement them, and an unrecognised-flag warning for a stock
/// OTP `vm.args` entry is the correct signal.
pub const RECOGNIZED_VM_FLAGS: &[&str] = &[
    "+D",      // debugger support
    "+P",      // max_processes
    "+Q",      // max_ports
    "+S",      // schedulers (N or N:M)
    "+t",      // atom_table_size
    "+A",      // async_threads
    "+e",      // max_tables
    "+zdbbl",  // dist_buf_busy_limit (KB)
    "+zdntgc", // delayed node-table garbage collection
    "+Bd",     // break_mode = Default
    "+Bi",     // break_mode = Ignore
    "+Bc",     // break_mode = Cooperative
    "+W",      // warning_map (w/e/i)
    "+K",      // kernel_poll (no-op on tokio)
    "+stbt",   // scheduler_bind_type (tolerant)
    "+sbt",    // scheduler_bind_type (strict)
    "+fnl",    // filename_encoding = Latin1
    "+fnu",    // filename_encoding = Utf8 (also +fnuw / +fnui / +fnue)
    "+fna",    // filename_encoding = Auto (also +fnaw / +fnai / +fnae)
    "+pc",     // printable_range (latin1 | unicode)
    "+C",      // time_warp_mode (no_time_warp | single_time_warp | multi_time_warp)
];

/// This node's own cookie from `-setcookie`, under OTP's multiplicity rule.
///
/// `auth:init_setcookie/3` collects every arity-0 and arity-1 `-setcookie`
/// occurrence and honours the result only when it is *exactly one* occurrence
/// carrying *exactly one* value. Any other combination -- two of them, even
/// with identical values, or a bare `-setcookie` with no value at all -- is
/// treated as though the flag were absent, and the cookie falls back to
/// `~/.erlang.cookie`. OTP's own comment calls this legacy behaviour and keeps
/// it deliberately.
///
/// Taking the first occurrence instead is not a harmless simplification, and
/// two identical flags is not a contrived input. `peer` passes `-setcookie` in
/// a child node's argv while an inherited `ERL_FLAGS` supplies a second copy,
/// so a duplicate is what a peer node ordinarily sees; C BEAM then falls back
/// to the home cookie while DREAM honoured the flag, and the two disagreed at
/// the handshake. DREAM accepting a connection C BEAM rejects is the wrong
/// direction for a divergence to run.
///
/// Arity-2 occurrences (`-setcookie Node Cookie`) name *another* node's cookie
/// and never contribute to this one; arity 3 and above OTP ignores outright.
/// Neither is projected here -- per-node cookies are a distribution-table
/// concern rather than a CLI override -- but both are excluded from the count,
/// exactly as OTP excludes them, so a per-node cookie beside our own does not
/// silently cancel it.
fn our_cookie(args: &VmArgs) -> Option<String> {
    let mut ours = args
        .flags_named("-setcookie")
        .filter(|flag| flag.args.len() <= 1);
    let first = ours.next()?;
    if ours.next().is_some() {
        return None;
    }
    // A bare `-setcookie` with no value is an arity-0 occurrence: collected,
    // but never a cookie. `.filter(|s| !s.is_empty())` keeps DREAM's existing
    // reading of an empty value as "unset" rather than as the `''` cookie.
    first.args.first().cloned().filter(|s| !s.is_empty())
}

impl CliOverrides {
    /// Project a parsed `vm.args` into CLI-rung overrides.
    ///
    /// Recognised flags:
    /// - `-name` / `-sname` -> [`CliOverrides::node`]. When both forms are
    ///   present, `-sname` wins regardless of source order, matching OTP's
    ///   `inet_config:erl_dist_mode/0`; the first value of that form wins.
    ///   `${VAR}` references in the value are substituted against the process
    ///   environment (k8s downward-API pattern; unknown vars are left as the
    ///   literal `${VAR}`).
    /// - `-setcookie` -> [`CliOverrides::cookie`], under OTP's multiplicity
    ///   rule rather than first-wins: a single arity-1 occurrence sets the
    ///   cookie and any other combination behaves as though the flag were
    ///   absent, exactly as `auth:init_setcookie/3` does.
    /// - `-mode interactive | embedded` -> [`CliOverrides::boot_mode`]. Unknown
    ///   values are stored as `None` (the resolver will use the default); the
    ///   caller is responsible for surfacing the error if needed (the raw
    ///   string is available via [`vm_arg_value`] for diagnostic purposes).
    ///   An empty first occurrence selects interactive mode, even when a later
    ///   occurrence says embedded. Multiple values fail startup validation.
    ///
    /// Code-path flags (`-pa`/`-pz`) and the log level are NOT projected here:
    /// `-pa`/`-pz` feed the code-server resolver directly, while the CLI layer
    /// resolves logging from OTP's `kernel` application environment (`sys.config`
    /// and `-kernel logger_level LEVEL`). Unrecognised flags are available via
    /// [`vm_arg_value`].
    pub fn from_vm_args(args: &VmArgs) -> Self {
        let first_value = |name: &str| {
            args.flags_named(name)
                .find_map(|f| f.args.first().cloned())
                .filter(|s| !s.is_empty())
        };
        // Apply ${VAR} substitution to the node name so vm.args entries like
        // `-name myapp-${POD_IP}@cluster.local` work with the k8s downward API.
        let (node_raw, node_name_mode) = if let Some(node) = first_value("-sname") {
            (Some(node), Some(NodeNameMode::Short))
        } else if let Some(node) = first_value("-name") {
            (Some(node), Some(NodeNameMode::Long))
        } else {
            (None, None)
        };
        // `-mode interactive | embedded` -- first occurrence wins (OTP takes the
        // first `-mode` flag, `erl` does not stack them).
        let boot_mode =
            args.flags_named("-mode")
                .next()
                .and_then(|flag| match flag.args.as_slice() {
                    [value] => BootMode::parse(value),
                    _ => Some(BootMode::Interactive),
                });
        CliOverrides {
            node: node_raw
                .map(|v| substitute_env_vars(&v))
                .filter(|v| !v.is_empty()),
            node_name_mode,
            cookie: our_cookie(args),
            log_level: None,
            // No `vm.args` flag projects to the EPMD address (OTP carries it as
            // the `ERL_EPMD_ADDRESS`/`ERL_EPMD_PORT` environment, not a `-flag`);
            // the daemon's `--epmd-address` is the explicit CLI rung.
            epmd_address: None,
            // No `vm.args` flag projects to the EPMD mode; the daemon's
            // `--epmd-mode` is the explicit CLI rung (and `DREAM_EPMD_MODE` the
            // env rung).
            epmd_mode: None,
            boot_mode,
            // No `vm.args` flag projects to the health probe bind address; it
            // is a DREAM-only knob (no OTP equivalent). The daemon's
            // `--healthz-addr` is the explicit CLI rung.
            health_bind: None,
            // No `vm.args` flag for crashdump format; the daemon's
            // `--crashdump-format` is the explicit CLI rung.
            crashdump_format: None,
        }
    }

    /// Merge `self` over `lower`: a field set in `self` wins; an unset field
    /// falls through to `lower`. Used to layer explicit CLI flags (`self`)
    /// over a `vm.args` projection (`lower`) at the same precedence rung,
    /// with the explicit flag taking priority.
    pub fn merge_over(self, lower: CliOverrides) -> CliOverrides {
        let (node, node_name_mode) = if self.node.is_some() {
            (self.node, self.node_name_mode)
        } else {
            (lower.node, lower.node_name_mode)
        };
        CliOverrides {
            node,
            node_name_mode,
            cookie: self.cookie.or(lower.cookie),
            log_level: self.log_level.or(lower.log_level),
            epmd_address: self.epmd_address.or(lower.epmd_address),
            epmd_mode: self.epmd_mode.or(lower.epmd_mode),
            boot_mode: self.boot_mode.or(lower.boot_mode),
            health_bind: self.health_bind.or(lower.health_bind),
            crashdump_format: self.crashdump_format.or(lower.crashdump_format),
        }
    }
}

/// Parse the `+`-prefixed VM-capacity flags out of a [`VmArgs`] into a
/// [`VmFlags`].
///
/// Recognised flags and their `VmFlag.name` values (note: `parse_vm_args`
/// stores the raw token, so `+P` is stored as `"+P"`):
///
/// | Name    | VmFlags field          | Expected args            |
/// |---------|------------------------|--------------------------|
/// | `+P`    | `max_processes`        | single integer           |
/// | `+Q`    | `max_ports`            | single integer           |
/// | `+S`    | scheduler counts       | `N`, `N:M`, `N:`, or `:M`|
/// | `+t`    | `atom_table_size`      | single integer           |
/// | `+A`    | `async_threads`        | single integer           |
/// | `+e`    | `max_tables`           | single integer           |
/// | `+zdbbl`| `dist_buf_busy_limit`  | single integer (KB)      |
/// | `+zdntgc` / `+zdntgcVALUE` | `node_table_gc_delay` | `0..100000000` or `infinity` |
/// | `+Bd`   | `break_mode`           | (none)                   |
/// | `+Bi`   | `break_mode`           | (none)                   |
/// | `+Bc`   | `break_mode`           | (none)                   |
/// | `+W` / `+WVALUE` | `warning_map` | `w`, `e`, or `i` |
/// | `+K`    | `kernel_poll`          | `true` or `false`        |
/// | `+stbt` / `+stbtX` | `scheduler_bind_type`  | bind-type string         |
/// | `+sbt` / `+sbtX`   | `scheduler_bind_type`  | bind-type string         |
/// | `+fnl`  | `filename_encoding`    | (glued: `l`)             |
/// | `+fnu*` | `filename_encoding`    | (glued: `u`, `uw`/`ui`/`ue`) |
/// | `+fna*` | `filename_encoding`    | (glued: `a`, `aw`/`ai`/`ae`) |
/// | `+pc` / `+pcVALUE` | `printable_range` | `latin1` or `unicode` |
/// | `+C` / `+CVALUE` | `time_warp_mode` | `no_time_warp`, `single_time_warp`, or `multi_time_warp` |
///
/// Unrecognised `+`-prefixed flags are returned separately so the caller can
/// warn the operator. Use [`parse_vm_flags_checked`] on startup paths: it
/// rejects malformed values for recognized capacity flags that OTP treats as
/// usage errors. This permissive function remains useful to read one setting
/// from partially supported arguments.
///
/// OTP translates the `+` flags in `erlexec.c` (the switch on
/// `argv[i][1]` covers the full set).
pub fn parse_vm_flags(args: &VmArgs) -> (VmFlags, Vec<String>) {
    let (flags, mut unknown, invalid) = parse_vm_flags_inner(args);
    unknown.extend(invalid.into_iter().map(|entry| entry.flag.to_owned()));
    (flags, unknown)
}

/// Parse VM flags for node startup.
///
/// Unlike [`parse_vm_flags`], this rejects malformed or out-of-range `+P`,
/// `+Q`, `+zdbbl`, and `+zdntgc` values. OTP exits through its usage path for these
/// recognized invalid settings; silently selecting a default could start a
/// node with materially different resource limits.
///
/// # Errors
///
/// Returns [`ConfigError::BadVmFlag`] for the first recognized capacity flag
/// (`+P`, `+Q`, `+zdbbl`, `+zdntgc`) whose value is missing, non-numeric, or outside
/// OTP's accepted range. Unrecognised flags remain in the returned list, not
/// the error.
pub fn parse_vm_flags_checked(args: &VmArgs) -> Result<(VmFlags, Vec<String>), ConfigError> {
    let (flags, unknown, mut invalid) = parse_vm_flags_inner(args);
    if let Some(entry) = invalid.drain(..).next() {
        return Err(ConfigError::BadVmFlag {
            flag: entry.flag,
            value: entry.value,
            expected: entry.expected,
        });
    }
    Ok((flags, unknown))
}

#[derive(Debug)]
struct InvalidVmFlag {
    flag: &'static str,
    value: String,
    expected: &'static str,
}

fn parse_vm_flags_inner(args: &VmArgs) -> (VmFlags, Vec<String>, Vec<InvalidVmFlag>) {
    let mut flags = VmFlags::default();
    let mut unknown: Vec<String> = Vec::new();
    let mut invalid = Vec::new();

    for flag in &args.flags {
        // Only `+`-prefixed flags are VM-capacity flags; `-` flags are
        // init-args (node name, code paths, user flags, etc.).
        if !flag.name.starts_with('+') {
            continue;
        }

        if let Some(suffix) = flag.name.strip_prefix("+zdntgc") {
            let value = if suffix.is_empty() {
                flag.args.first().map(String::as_str).unwrap_or("")
            } else {
                suffix
            };
            flags.node_table_gc_delay = parse_node_table_gc_delay(value);
            if flags.node_table_gc_delay.is_none() {
                invalid.push(InvalidVmFlag {
                    flag: "+zdntgc",
                    value: value.to_owned(),
                    expected: "an integer from 0 to 100000000, or infinity",
                });
            }
            continue;
        }

        // `+fnl` / `+fnu[wie]` / `+fna[wie]` -- filename encoding. OTP glues
        // the encoding letter and the optional warning-mode suffix onto `+fn`
        // (`erl_init.c` reads `argv[i]+3`), so these arrive as one token rather
        // than a flag + separate arg. Dispatch on the `+fn` prefix before the
        // exact-name match below. A bad suffix (`+fnz`, `+fnl x`) falls through
        // to the unknown list, downgrading OTP's `erts_usage()` abort to the
        // standard unrecognised-flag warning.
        if let Some(enc_arg) = flag.name.strip_prefix("+fn") {
            match FilenameEncoding::parse(enc_arg) {
                Some((enc, mode)) => {
                    flags.filename_encoding = Some(enc);
                    flags.filename_warning_mode = mode;
                }
                None => unknown.push(flag.name.clone()),
            }
            continue;
        }

        if let Some(value) = flag
            .name
            .strip_prefix("+W")
            .filter(|value| !value.is_empty())
        {
            match parse_warning_map(value) {
                Some(warning_map) => flags.warning_map = Some(warning_map),
                None => unknown.push(flag.name.clone()),
            }
            continue;
        }

        if let Some(value) = flag
            .name
            .strip_prefix("+pc")
            .filter(|value| !value.is_empty())
        {
            match parse_printable_range(value) {
                Some(range) => flags.printable_range = Some(range),
                None => unknown.push(flag.name.clone()),
            }
            continue;
        }

        if let Some(value) = flag
            .name
            .strip_prefix("+C")
            .filter(|value| !value.is_empty())
        {
            match parse_time_warp_mode(value) {
                Some(mode) => flags.time_warp_mode = Some(mode),
                None => unknown.push(flag.name.clone()),
            }
            continue;
        }

        if let Some((name, value)) = glued_numeric_flag_arg(&flag.name) {
            // OTP's legacy request selects a table implementation, not a
            // capacity. DREAM retains its own representation and prior limit.
            if matches!(name, "+P" | "+Q") && value == "legacy" {
                continue;
            }
            match name {
                "+P" => {
                    flags.max_processes = parse_bounded_u64(
                        value,
                        "+P",
                        &mut invalid,
                        MIN_PROCESS_OR_PORT_LIMIT..=MAX_PROCESS_OR_PORT_LIMIT,
                        "an integer from 1024 to 134217727",
                    );
                }
                "+Q" => {
                    flags.max_ports = parse_bounded_u64(
                        value,
                        "+Q",
                        &mut invalid,
                        MIN_PROCESS_OR_PORT_LIMIT..=MAX_PROCESS_OR_PORT_LIMIT,
                        "an integer from 1024 to 134217727",
                    );
                }
                "+S" => match parse_scheduler_arg(value) {
                    Some((total, online)) => {
                        flags.schedulers = total;
                        flags.schedulers_online = online;
                    }
                    None => unknown.push(flag.name.clone()),
                },
                "+t" => match value.parse::<u64>() {
                    Ok(n) => flags.atom_table_size = Some(n),
                    Err(_) => unknown.push(flag.name.clone()),
                },
                "+A" => match value.parse::<u32>() {
                    Ok(n) => flags.async_threads = Some(n),
                    Err(_) => unknown.push(flag.name.clone()),
                },
                "+e" => match value.parse::<u32>() {
                    Ok(n) => flags.max_tables = Some(n),
                    Err(_) => unknown.push(flag.name.clone()),
                },
                "+zdbbl" => {
                    flags.dist_buf_busy_limit = parse_dist_buffer_limit(value, &mut invalid);
                }
                _ => unreachable!("glued numeric helper returned unsupported flag"),
            }
            continue;
        }

        if let Some(bt_arg) = scheduler_bind_type_arg(&flag.name, flag.args.first()) {
            match SchedulerBindType::parse(bt_arg) {
                Some(bt) => flags.scheduler_bind_type = Some(bt),
                None => unknown.push(flag.name.clone()),
            }
            continue;
        }

        match flag.name.as_str() {
            "+D" => flags.debugger_enabled = true,
            "+P" => {
                if let Some(value) = flag.args.first() {
                    if value == "legacy" {
                        continue;
                    }
                    flags.max_processes = parse_bounded_u64(
                        value,
                        "+P",
                        &mut invalid,
                        MIN_PROCESS_OR_PORT_LIMIT..=MAX_PROCESS_OR_PORT_LIMIT,
                        "an integer from 1024 to 134217727",
                    );
                } else {
                    invalid.push(InvalidVmFlag {
                        flag: "+P",
                        value: "<missing>".to_owned(),
                        expected: "an integer from 1024 to 134217727",
                    });
                }
            }
            "+Q" => {
                if let Some(value) = flag.args.first() {
                    if value == "legacy" {
                        continue;
                    }
                    flags.max_ports = parse_bounded_u64(
                        value,
                        "+Q",
                        &mut invalid,
                        MIN_PROCESS_OR_PORT_LIMIT..=MAX_PROCESS_OR_PORT_LIMIT,
                        "an integer from 1024 to 134217727",
                    );
                } else {
                    invalid.push(InvalidVmFlag {
                        flag: "+Q",
                        value: "<missing>".to_owned(),
                        expected: "an integer from 1024 to 134217727",
                    });
                }
            }
            "+S" => {
                // OTP accepts `N`, `N:M`, `N:`, and `:M`. Zero resets either
                // side to its host default; negative values are offsets from
                // that default. Host-relative resolution happens in the CLI.
                if let Some(val) = flag.args.first() {
                    match parse_scheduler_arg(val) {
                        Some((total, online)) => {
                            flags.schedulers = total;
                            flags.schedulers_online = online;
                        }
                        None => unknown.push(flag.name.clone()),
                    }
                } else {
                    unknown.push(flag.name.clone());
                }
            }
            "+t" => {
                if let Some(n) = parse_u64_arg(&flag.args, &flag.name, &mut unknown) {
                    flags.atom_table_size = Some(n);
                }
            }
            "+A" => {
                if let Some(n) = parse_u32_arg(&flag.args, &flag.name, &mut unknown) {
                    flags.async_threads = Some(n);
                }
            }
            "+e" => {
                if let Some(n) = parse_u32_arg(&flag.args, &flag.name, &mut unknown) {
                    flags.max_tables = Some(n);
                }
            }
            "+zdbbl" => {
                if let Some(value) = flag.args.first() {
                    flags.dist_buf_busy_limit = parse_dist_buffer_limit(value, &mut invalid);
                } else {
                    invalid.push(InvalidVmFlag {
                        flag: "+zdbbl",
                        value: "<missing>".to_owned(),
                        expected: "an integer from 1 to 2097151 kilobytes",
                    });
                }
            }
            "+Bd" => flags.break_mode = Some(BreakMode::Default),
            "+Bi" => flags.break_mode = Some(BreakMode::Ignore),
            "+Bc" => flags.break_mode = Some(BreakMode::Cooperative),
            "+W" => match flag.args.first().and_then(|value| parse_warning_map(value)) {
                Some(warning_map) => flags.warning_map = Some(warning_map),
                _ => unknown.push(flag.name.clone()),
            },
            "+K" => match flag.args.first().map(String::as_str) {
                Some("true") => flags.kernel_poll = Some(true),
                Some("false") => flags.kernel_poll = Some(false),
                _ => unknown.push(flag.name.clone()),
            },
            // `+pc latin1|unicode` -- node-wide printable-character range.
            "+pc" => match flag
                .args
                .first()
                .and_then(|value| parse_printable_range(value))
            {
                Some(range) => flags.printable_range = Some(range),
                _ => unknown.push(flag.name.clone()),
            },
            // `+C no_time_warp|single_time_warp|multi_time_warp` selects the
            // node's time-warp mode.
            "+C" => match flag
                .args
                .first()
                .and_then(|value| parse_time_warp_mode(value))
            {
                Some(mode) => flags.time_warp_mode = Some(mode),
                _ => unknown.push(flag.name.clone()),
            },
            // Other `+` flags that OTP passes through to the emulator
            // (+R, +T, +M*, +n, +i, +SP, +SDcpu/SDio, +IOt, +IOp,
            // +B with trailing arg, +Di, +J, etc.).  Accept-and-ignore so a
            // stock `vm.args` from an OTP release does not error out.
            _ => unknown.push(flag.name.clone()),
        }
    }

    (flags, unknown, invalid)
}

fn parse_node_table_gc_delay(value: &str) -> Option<NodeTableGcDelay> {
    if value == "infinity" {
        return Some(NodeTableGcDelay::Infinity);
    }
    // erl_init.c uses strtol: leading ASCII whitespace and a sign are valid,
    // while trailing input and values outside the explicit range are not.
    let value = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let seconds = u32::try_from(value.parse::<i64>().ok()?).ok()?;
    (seconds <= 100_000_000).then_some(NodeTableGcDelay::Seconds(seconds))
}

fn parse_warning_map(value: &str) -> Option<WarningMap> {
    match value {
        "w" => Some(WarningMap::Warning),
        "e" => Some(WarningMap::Error),
        "i" => Some(WarningMap::Info),
        _ => None,
    }
}

fn parse_printable_range(value: &str) -> Option<PrintableRange> {
    match value {
        "latin1" => Some(PrintableRange::Latin1),
        "unicode" => Some(PrintableRange::Unicode),
        _ => None,
    }
}

fn parse_time_warp_mode(value: &str) -> Option<TimeWarpMode> {
    match value {
        "no_time_warp" => Some(TimeWarpMode::NoTimeWarp),
        "single_time_warp" => Some(TimeWarpMode::SingleTimeWarp),
        "multi_time_warp" => Some(TimeWarpMode::MultiTimeWarp),
        _ => None,
    }
}

/// Parse OTP's documented `+S` grammar without resolving host-relative values.
///
/// The two returned values are the total and initially-online halves. Either
/// half may be omitted only when a colon is present (`N:` / `:M`); both cannot
/// be omitted. Signed values are retained because zero and negatives are
/// meaningful relative to the host defaults.
pub fn parse_scheduler_arg(value: &str) -> Option<(Option<i32>, Option<i32>)> {
    let parse_half = |half: &str| {
        if half.is_empty() {
            Some(None)
        } else {
            half.parse::<i32>().ok().map(Some)
        }
    };

    if let Some((total, online)) = value.split_once(':') {
        if online.contains(':') {
            return None;
        }
        let total = parse_half(total)?;
        let online = parse_half(online)?;
        (total.is_some() || online.is_some()).then_some((total, online))
    } else {
        value.parse::<i32>().ok().map(|total| (Some(total), None))
    }
}

fn glued_numeric_flag_arg(name: &str) -> Option<(&'static str, &str)> {
    for prefix in ["+zdbbl", "+P", "+Q", "+S", "+t", "+A", "+e"] {
        if let Some(value) = name.strip_prefix(prefix)
            && !value.is_empty()
            && value.as_bytes().first().is_some_and(|byte| {
                matches!(prefix, "+P" | "+Q" | "+zdbbl")
                    || byte.is_ascii_digit()
                    || matches!(byte, b'-' | b'+')
                    || (prefix == "+S" && *byte == b':')
            })
        {
            return Some((prefix, value));
        }
    }
    None
}

fn scheduler_bind_type_arg<'a>(name: &'a str, first_arg: Option<&'a String>) -> Option<&'a str> {
    if name == "+sbt" || name == "+stbt" {
        return first_arg.map(String::as_str);
    }
    name.strip_prefix("+stbt")
        .filter(|suffix| !suffix.is_empty())
        .or_else(|| {
            name.strip_prefix("+sbt")
                .filter(|suffix| !suffix.is_empty())
        })
}

// ---------------------------------------------------------------------------
// Unrecognised-flag reporting
// ---------------------------------------------------------------------------

/// Report unrecognised `+` flags from [`parse_vm_flags`]'s `unknown` list.
///
/// Call this immediately after [`parse_vm_flags`] on the main startup path,
/// not on the quiet advisory-defaults or `+A`-extraction paths (those
/// intentionally discard the unknown list).
///
/// # Normal mode (default)
///
/// Each unknown flag is logged at `WARN` via `tracing`. The VM keeps starting;
/// typos are visible without killing an existing deployment.
///
/// # Strict mode (`DREAM_STRICT_VM_FLAGS=1`)
///
/// When the `DREAM_STRICT_VM_FLAGS` environment variable is set to `1`, the
/// first unknown flag short-circuits with [`ConfigError::UnrecognizedVmFlag`].
/// Use this in CI or pre-flight checks where a typo must be a hard failure.
///
/// Centralising the logic keeps every call site consistent and lets
/// [`RECOGNIZED_VM_FLAGS`] serve as the single source of truth for both
/// parsing and reporting.
///
/// OTP's `erlexec.c` emits its own `fprintf(stderr, ...)` warnings on some
/// unknown flags; this is the DREAM equivalent.
///
/// # Errors
///
/// Returns [`ConfigError::UnrecognizedVmFlag`] naming the first entry in
/// `unknown` when `DREAM_STRICT_VM_FLAGS=1` is set in the process
/// environment. Otherwise every unknown flag is logged and this always
/// returns `Ok(())`.
pub fn report_unrecognized_vm_flags(unknown: &[String]) -> Result<(), ConfigError> {
    let strict = std::env::var("DREAM_STRICT_VM_FLAGS")
        .map(|v| v == "1")
        .unwrap_or(false);
    report_unrecognized_vm_flags_inner(unknown, strict)
}

/// Inner implementation, split out so tests can control the strict flag
/// without mutating process environment variables (which are unsafe to set/
/// remove from multiple threads in the same process).
fn report_unrecognized_vm_flags_inner(unknown: &[String], strict: bool) -> Result<(), ConfigError> {
    for name in unknown {
        if strict {
            return Err(ConfigError::UnrecognizedVmFlag(name.clone()));
        }
        tracing::warn!(
            flag = %name,
            "unrecognised +flag in vm.args; flag accepted and ignored \
             (set DREAM_STRICT_VM_FLAGS=1 to treat as an error)"
        );
    }
    Ok(())
}

/// Parse the first element of `args` as a `u64`. On failure, pushes `flag_name`
/// into `unknown` and returns `None`.
fn parse_u64_arg(args: &[String], flag_name: &str, unknown: &mut Vec<String>) -> Option<u64> {
    match args.first().and_then(|s| s.parse::<u64>().ok()) {
        Some(n) => Some(n),
        None => {
            unknown.push(flag_name.to_owned());
            None
        }
    }
}

/// Parse the first element of `args` as a `u32`. On failure, pushes `flag_name`
/// into `unknown` and returns `None`.
fn parse_u32_arg(args: &[String], flag_name: &str, unknown: &mut Vec<String>) -> Option<u32> {
    match args.first().and_then(|s| s.parse::<u32>().ok()) {
        Some(n) => Some(n),
        None => {
            unknown.push(flag_name.to_owned());
            None
        }
    }
}

fn parse_bounded_u64(
    value: &str,
    flag: &'static str,
    invalid: &mut Vec<InvalidVmFlag>,
    range: std::ops::RangeInclusive<u64>,
    expected: &'static str,
) -> Option<u64> {
    match value.parse::<u64>() {
        Ok(value) if range.contains(&value) => Some(value),
        _ => {
            invalid.push(InvalidVmFlag {
                flag,
                value: value.to_owned(),
                expected,
            });
            None
        }
    }
}

fn parse_dist_buffer_limit(value: &str, invalid: &mut Vec<InvalidVmFlag>) -> Option<u64> {
    parse_bounded_u64(
        value,
        "+zdbbl",
        invalid,
        1..=MAX_DIST_BUFFER_KB,
        "an integer from 1 to 2097151 kilobytes",
    )
    .map(|kilobytes| kilobytes * 1_024)
}

/// Validate the `-mode` flag value in a parsed [`VmArgs`].
///
/// Returns `Ok(())` when the flag is absent or carries a recognised value
/// (`interactive`, `embedded`). Returns [`ConfigError::BadBootMode`] when the
/// flag is present with an unrecognised value.
///
/// Call this after [`CliOverrides::from_vm_args`] on the startup path whenever
/// an unrecognised `-mode` should be a hard error rather than a silent default.
/// The validation is split out from `from_vm_args` so that callers that
/// intentionally accept unknown values (test harnesses, advisory defaults) are
/// not forced to handle the error.
///
/// # Errors
///
/// Returns [`ConfigError::BadBootMode`] when the `-mode` flag is present with
/// a value that is not `interactive`, `embedded`, or `minimal`.
pub fn validate_mode_flag(args: &VmArgs) -> Result<(), ConfigError> {
    if let Some(flag) = args.flags_named("-mode").next() {
        match flag.args.as_slice() {
            [] => {}
            [value] if BootMode::parse(value).is_some() => {}
            _ => return Err(ConfigError::BadBootMode(flag.args.join(" "))),
        }
    }
    Ok(())
}

/// The value of the first `-Name` flag in `args`, for generic release knobs
/// DREAM does not model as typed fields. Returns the flag's first argument, or
/// `None` if the flag is absent or carries no argument.
///
/// `name` is the bare flag name *including* its leading `-` (e.g. `"-proto_dist"`).
pub fn vm_arg_value<'a>(args: &'a VmArgs, name: &str) -> Option<&'a str> {
    // erly-config's `flags_named` ties the flag-name borrow to the iterator's
    // lifetime; iterate `flags` directly so the returned `&str` borrows only
    // from `args`, not from `name`.
    args.flags
        .iter()
        .find(|f| f.name == name)
        .and_then(|f| f.args.first())
        .map(String::as_str)
}

/// Resolve the distribution `epmd_module` from a parsed [`VmArgs`], mirroring
/// `net_kernel:epmd_module/0`.
///
/// OTP reads exactly two sources: `application:get_env(kernel, epmd_module)`
/// and `init:get_argument(epmd_module)`.
///
/// - The kernel application env `epmd_module`. On the command line or in
///   `vm.args` this is `-kernel epmd_module Mod` (a `-Application Par Val`
///   pair, so the `-kernel` flag carries `["epmd_module", "Mod"]` among its
///   args).
/// - The init argument `-epmd_module Mod`
///   (`init:get_argument(epmd_module)`).
///
/// Resolution mirrors OTP's `case {ModuleParameterResult,
/// ModuleArgumentResult}`:
///
/// - neither set yields `Ok(None)` (the effective module is the default
///   `erl_epmd`; callers use [`super::DistConfig::effective_epmd_module`]);
/// - only one set yields `Ok(Some(module))`;
/// - both set yields [`ConfigError::EpmdModuleConflict`], byte-identical to
///   OTP's `{invalid_configuration, "either -epmd_module or kernel epmd_module
///   should be specified, not both"}`.
///
/// Like [`validate_mode_flag`], this is split out of the infallible
/// [`CliOverrides::from_vm_args`] projection so the startup path can surface the
/// conflict as a hard error while quiet paths ignore it. The boot path stores
/// the `Ok(Some(_))` / `Ok(None)` result into
/// [`super::DistConfig::epmd_module`].
///
/// # Errors
///
/// Returns [`ConfigError::EpmdModuleConflict`] when both `-kernel
/// epmd_module Mod` and `-epmd_module Mod` are present in `args`, mirroring
/// OTP's `{invalid_configuration, ...}` rejection of specifying both.
pub fn resolve_epmd_module(args: &VmArgs) -> Result<Option<String>, ConfigError> {
    // `-kernel epmd_module Mod`: scan every `-kernel` flag's args as sequential
    // `Par Val` pairs (OTP's `-Application Par1 Val1 Par2 Val2 ...` form) and
    // take the first `epmd_module` value.
    let kernel_module = args
        .flags_named("-kernel")
        .flat_map(|f| f.args.chunks_exact(2))
        .find(|pair| pair[0] == "epmd_module")
        .map(|pair| pair[1].clone());

    // `-epmd_module Mod`: the init-argument form; first occurrence wins.
    let arg_module = args
        .flags_named("-epmd_module")
        .find_map(|f| f.args.first().cloned());

    match (kernel_module, arg_module) {
        (Some(_), Some(_)) => Err(ConfigError::EpmdModuleConflict),
        (Some(m), None) | (None, Some(m)) => Ok(Some(m)),
        (None, None) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_config::parse_vm_args;

    fn parse(src: &str) -> VmArgs {
        parse_vm_args(src.as_bytes()).expect("vm.args parses")
    }

    #[test]
    fn checked_capacity_flags_reject_malformed_split_and_glued_values() {
        for source in [
            "+Pbad",
            "+Qbad",
            "+zdbblbad",
            "+P bad",
            "+Q bad",
            "+zdbbl bad",
        ] {
            assert!(parse_vm_flags_checked(&parse(source)).is_err(), "{source}");
        }
        let (_, unknown) = parse_vm_flags_checked(&parse("+SDcpu 1")).unwrap();
        assert_eq!(unknown, vec!["+SDcpu"]);
    }

    #[test]
    fn legacy_table_requests_preserve_explicit_capacities() {
        for source in [
            "+P 4096\n+P legacy\n+Q 8192\n+Q legacy",
            "+P4096\n+Plegacy\n+Q8192\n+Qlegacy",
        ] {
            let (flags, unknown) = parse_vm_flags_checked(&parse(source)).unwrap();
            assert_eq!(flags.max_processes, Some(4096));
            assert_eq!(flags.max_ports, Some(8192));
            assert!(unknown.is_empty());
        }
        let (flags, _) = parse_vm_flags_checked(&parse("+P legacy\n+Q legacy")).unwrap();
        assert_eq!(flags.max_processes, None);
        assert_eq!(flags.max_ports, None);
    }

    #[test]
    fn empty_first_mode_occurrence_remains_interactive() {
        let args = parse("-mode\n-mode embedded\n");
        assert_eq!(
            CliOverrides::from_vm_args(&args).boot_mode,
            Some(BootMode::Interactive)
        );
        assert!(validate_mode_flag(&args).is_ok());
        let args = parse("-mode embedded extra\n");
        assert_ne!(
            CliOverrides::from_vm_args(&args).boot_mode,
            Some(BootMode::Embedded)
        );
        assert!(validate_mode_flag(&args).is_err());
    }

    #[test]
    fn name_and_setcookie_project_to_overrides() {
        let args = parse("-name dream@host\n-setcookie s3cret\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("dream@host"));
        assert_eq!(cli.node_name_mode, Some(NodeNameMode::Long));
        assert_eq!(cli.cookie.as_deref(), Some("s3cret"));
    }

    /// OTP's `auth:init_setcookie/3` honours `-setcookie` only when there is
    /// exactly one arity-1 occurrence. Two of them -- even identical ones --
    /// mean "no cookie set", and the node falls back to `~/.erlang.cookie`.
    ///
    /// The duplicate is not hypothetical: `peer` puts `-setcookie` in a child
    /// node's argv while an inherited `ERL_FLAGS` supplies a second copy, so
    /// every peer node started that way sees two. Honouring the first made
    /// DREAM complete a handshake C BEAM refused.
    #[test]
    fn duplicate_setcookie_cancels_like_otp() {
        let args = parse("-setcookie dream_corpus_cookie\n-setcookie dream_corpus_cookie\n");
        assert_eq!(CliOverrides::from_vm_args(&args).cookie, None);
    }

    #[test]
    fn differing_duplicate_setcookie_also_cancels() {
        let args = parse("-setcookie first\n-setcookie second\n");
        assert_eq!(CliOverrides::from_vm_args(&args).cookie, None);
    }

    /// An arity-2 occurrence names ANOTHER node's cookie. OTP collects those
    /// separately, so one sitting beside our own must not make our own look
    /// like a duplicate and cancel it.
    #[test]
    fn per_node_setcookie_does_not_cancel_our_own() {
        let args = parse("-setcookie ours\n-setcookie other@host theirs\n");
        assert_eq!(
            CliOverrides::from_vm_args(&args).cookie.as_deref(),
            Some("ours")
        );
    }

    /// A bare `-setcookie` with no value is an arity-0 occurrence: OTP counts
    /// it, so it cancels a real one just as a second value would.
    #[test]
    fn bare_setcookie_cancels_a_real_one() {
        let args = parse("-setcookie\n-setcookie ours\n");
        assert_eq!(CliOverrides::from_vm_args(&args).cookie, None);
    }

    #[test]
    fn sname_is_accepted_as_node() {
        let args = parse("-sname dream\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("dream"));
        assert_eq!(cli.node_name_mode, Some(NodeNameMode::Short));
    }

    #[test]
    fn sname_takes_precedence_over_name_when_name_appears_first() {
        let args = parse("-name long@host\n-sname short\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("short"));
        assert_eq!(cli.node_name_mode, Some(NodeNameMode::Short));
    }

    #[test]
    fn sname_takes_precedence_over_name_when_sname_appears_first() {
        let args = parse("-sname short\n-name long@host\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node.as_deref(), Some("short"));
        assert_eq!(cli.node_name_mode, Some(NodeNameMode::Short));
    }

    #[test]
    fn first_value_of_the_selected_node_name_form_wins() {
        let sname = CliOverrides::from_vm_args(&parse("-sname first\n-sname second\n"));
        assert_eq!(sname.node.as_deref(), Some("first"));
        assert_eq!(sname.node_name_mode, Some(NodeNameMode::Short));

        let name = CliOverrides::from_vm_args(&parse("-name first@host\n-name second@host\n"));
        assert_eq!(name.node.as_deref(), Some("first@host"));
        assert_eq!(name.node_name_mode, Some(NodeNameMode::Long));
    }

    #[test]
    fn absent_flags_yield_none() {
        let args = parse("-noshell\n+P 1048576\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.node, None);
        assert_eq!(cli.node_name_mode, None);
        assert_eq!(cli.cookie, None);
    }

    #[test]
    fn generic_flag_value_is_accessible() {
        let args = parse("-proto_dist inet_tls\n");
        assert_eq!(vm_arg_value(&args, "-proto_dist"), Some("inet_tls"));
        assert_eq!(vm_arg_value(&args, "-missing"), None);
    }

    #[test]
    fn explicit_cli_flag_wins_over_vm_args_projection() {
        let from_args = CliOverrides::from_vm_args(&parse("-name args@host\n-setcookie c1\n"));
        let explicit = CliOverrides {
            node: Some("flag@host".into()),
            ..CliOverrides::default()
        };
        let merged = explicit.merge_over(from_args);
        // node: explicit flag wins; cookie: falls through to vm.args.
        assert_eq!(merged.node.as_deref(), Some("flag@host"));
        assert_eq!(merged.cookie.as_deref(), Some("c1"));
    }

    // -- parse_vm_flags --

    #[test]
    fn plus_p_sets_max_processes() {
        let args = parse("+P 1048576\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.max_processes, Some(1_048_576));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_q_sets_max_ports() {
        let args = parse("+Q 65536\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.max_ports, Some(65_536));
        assert!(unknown.is_empty());
    }

    #[test]
    fn process_and_port_limits_reject_values_outside_otp_range() {
        for source in ["+P 1023\n", "+P 134217728\n", "+Q1023\n", "+Q134217728\n"] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.max_processes, None, "source: {source:?}");
            assert_eq!(flags.max_ports, None, "source: {source:?}");
            assert_eq!(unknown.len(), 1, "source: {source:?}");
        }
    }

    #[test]
    fn checked_parser_fails_recognized_invalid_capacity_flags() {
        for source in [
            "+P 1023\n",
            "+P 134217728\n",
            "+Q1023\n",
            "+Q134217728\n",
            "+zdbbl 0\n",
            "+zdbbl2097152\n",
        ] {
            assert!(
                matches!(
                    parse_vm_flags_checked(&parse(source)),
                    Err(ConfigError::BadVmFlag { .. })
                ),
                "source: {source:?}"
            );
        }

        let (_, unknown) = parse_vm_flags_checked(&parse("+ZZfuture 1\n"))
            .expect("unknown flags remain forward-compatible");
        assert_eq!(unknown, vec!["+ZZfuture"]);
    }

    #[test]
    fn plus_s_n_sets_schedulers_total() {
        let args = parse("+S 4\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.schedulers, Some(4));
        assert_eq!(flags.schedulers_online, None);
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_s_n_colon_m_keeps_total_and_online() {
        let args = parse("+S 8:4\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.schedulers, Some(8));
        assert_eq!(flags.schedulers_online, Some(4));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_s_accepts_omitted_zero_and_relative_halves() {
        for (source, total, online) in [
            ("+S :3\n", None, Some(3)),
            ("+S 6:\n", Some(6), None),
            ("+S 0:0\n", Some(0), Some(0)),
            ("+S -1:-2\n", Some(-1), Some(-2)),
            ("+S8:4\n", Some(8), Some(4)),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.schedulers, total, "source: {source:?}");
            assert_eq!(flags.schedulers_online, online, "source: {source:?}");
            assert!(unknown.is_empty(), "source: {source:?}");
        }
    }

    #[test]
    fn plus_s_rejects_malformed_specs() {
        for source in ["+S :\n", "+S nope\n", "+S 4:nope\n", "+S 4:2:1\n"] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.schedulers, None, "source: {source:?}");
            assert_eq!(flags.schedulers_online, None, "source: {source:?}");
            assert_eq!(unknown, vec!["+S"], "source: {source:?}");
        }
    }

    #[test]
    fn plus_t_sets_atom_table_size() {
        let args = parse("+t 2097152\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.atom_table_size, Some(2_097_152));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_a_sets_async_threads() {
        let args = parse("+A 10\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.async_threads, Some(10));
        assert!(unknown.is_empty());
    }

    #[test]
    fn glued_plus_a_sets_async_threads() {
        let args = parse("+A1\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.async_threads, Some(1));
        assert!(unknown.is_empty());
    }

    #[test]
    fn glued_plus_p_sets_max_processes() {
        let args = parse("+P65536\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.max_processes, Some(65_536));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_e_sets_max_tables() {
        let args = parse("+e 2048\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.max_tables, Some(2_048));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_zdbbl_sets_dist_buf_busy_limit_in_bytes() {
        // +zdbbl arg is in KB; stored value is in bytes (KB * 1024).
        // OTP source: erl_init.c `erts_dist_buf_busy_limit = new_limit*1024`.
        let args = parse("+zdbbl 8192\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.dist_buf_busy_limit, Some(8_192 * 1024));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_zdbbl_rejects_zero_and_values_that_cannot_scale_to_bytes() {
        for source in [
            "+zdbbl 0\n",
            "+zdbbl 2097152\n",
            "+zdbbl18446744073709551615\n",
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.dist_buf_busy_limit, None, "source: {source:?}");
            assert_eq!(unknown.len(), 1, "source: {source:?}");
        }
    }

    #[test]
    fn node_table_gc_delay_accepts_glued_separate_and_infinite_values() {
        for (source, expected) in [
            ("+zdntgc 0\n", NodeTableGcDelay::Seconds(0)),
            ("+zdntgc60\n", NodeTableGcDelay::Seconds(60)),
            ("+zdntgc100000000\n", NodeTableGcDelay::Seconds(100_000_000)),
            ("+zdntgc infinity\n", NodeTableGcDelay::Infinity),
            ("+zdntgcinfinity\n", NodeTableGcDelay::Infinity),
        ] {
            let (flags, unknown) = parse_vm_flags_checked(&parse(source)).unwrap();
            assert_eq!(flags.node_table_gc_delay, Some(expected), "{source:?}");
            assert!(unknown.is_empty());
        }
        for value in ["-0", "+0", " \t+60", "\x0b60"] {
            assert!(parse_node_table_gc_delay(value).is_some(), "{value:?}");
        }
    }

    #[test]
    fn node_table_gc_delay_refuses_missing_invalid_and_out_of_range_values() {
        for source in [
            "+zdntgc\n",
            "+zdntgc-1\n",
            "+zdntgc100000001\n",
            "+zdntgcInfinite\n",
            "+zdntgc60x\n",
        ] {
            assert!(
                matches!(
                    parse_vm_flags_checked(&parse(source)),
                    Err(ConfigError::BadVmFlag {
                        flag: "+zdntgc",
                        ..
                    })
                ),
                "{source:?}"
            );
        }
        for value in [
            "60 ",
            "",
            " ",
            "999999999999999999999999999",
            "-1",
            "infinity ",
        ] {
            assert!(parse_node_table_gc_delay(value).is_none(), "{value:?}");
        }
    }

    #[test]
    fn plus_bd_bi_bc_set_break_mode() {
        let (f, _) = parse_vm_flags(&parse("+Bd\n"));
        assert_eq!(f.break_mode, Some(BreakMode::Default));

        let (f, _) = parse_vm_flags(&parse("+Bi\n"));
        assert_eq!(f.break_mode, Some(BreakMode::Ignore));

        let (f, _) = parse_vm_flags(&parse("+Bc\n"));
        assert_eq!(f.break_mode, Some(BreakMode::Cooperative));
    }

    #[test]
    fn plus_w_modes() {
        let (f, _) = parse_vm_flags(&parse("+W w\n"));
        assert_eq!(f.warning_map, Some(WarningMap::Warning));

        let (f, _) = parse_vm_flags(&parse("+W e\n"));
        assert_eq!(f.warning_map, Some(WarningMap::Error));

        let (f, _) = parse_vm_flags(&parse("+W i\n"));
        assert_eq!(f.warning_map, Some(WarningMap::Info));
    }

    #[test]
    fn plus_w_glued_modes() {
        for (input, expected) in [
            ("+Ww\n", WarningMap::Warning),
            ("+We\n", WarningMap::Error),
            ("+Wi\n", WarningMap::Info),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(input));
            assert_eq!(flags.warning_map, Some(expected), "input {input:?}");
            assert!(unknown.is_empty(), "input {input:?}");
        }
    }

    #[test]
    fn unrecognised_plus_flag_is_returned() {
        let args = parse("+MHas 128\n+ZZZunknown 42\n");
        let (flags, unknown) = parse_vm_flags(&args);
        // Neither field is set; both flags come back as unknown.
        assert_eq!(flags.max_processes, None);
        assert!(unknown.contains(&"+MHas".to_string()));
        assert!(unknown.contains(&"+ZZZunknown".to_string()));
    }

    #[test]
    fn minus_flags_are_ignored_by_parse_vm_flags() {
        // `-`-prefixed flags are init-args, not VM-capacity flags.
        let args = parse("-name n@h\n-noshell\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags, VmFlags::default());
        assert!(unknown.is_empty());
    }

    #[test]
    fn malformed_integer_arg_pushes_to_unknown() {
        let args = parse("+P notanumber\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.max_processes, None);
        assert!(unknown.contains(&"+P".to_string()));
    }

    // -- report_unrecognized_vm_flags --

    #[test]
    fn recognised_flag_produces_no_report() {
        // +P 1024 is a recognised flag; unknown list is empty; no error in
        // either mode.
        let args = parse("+P 1024\n");
        let (_flags, unknown) = parse_vm_flags(&args);
        assert!(
            unknown.is_empty(),
            "recognised +P must not appear in unknown"
        );
        assert!(report_unrecognized_vm_flags_inner(&unknown, false).is_ok());
        assert!(report_unrecognized_vm_flags_inner(&unknown, true).is_ok());
    }

    #[test]
    fn typo_flag_warns_in_normal_mode() {
        // +bogus is unsupported and goes into the unknown list.
        // In normal mode (strict = false) report returns Ok (warn-and-continue).
        // We cannot assert on the tracing WARN log without a subscriber, but we
        // verify the function does not return an error.
        let args = parse("+bogus 1024\n");
        let (_flags, unknown) = parse_vm_flags(&args);
        assert!(
            unknown.contains(&"+bogus".to_string()),
            "typo'd +bogus must appear in unknown"
        );
        assert!(
            report_unrecognized_vm_flags_inner(&unknown, false).is_ok(),
            "normal mode must warn-and-continue (Ok), not error"
        );
    }

    #[test]
    fn typo_flag_errors_in_strict_mode() {
        // strict = true: the first unknown flag must produce
        // ConfigError::UnrecognizedVmFlag.
        let args = parse("+bogus 1024\n");
        let (_flags, unknown) = parse_vm_flags(&args);
        match report_unrecognized_vm_flags_inner(&unknown, true) {
            Err(ConfigError::UnrecognizedVmFlag(name)) => {
                assert_eq!(name, "+bogus");
            }
            other => panic!("expected UnrecognizedVmFlag, got {other:?}"),
        }
    }

    // -- +K (kernel_poll) -----------------------------------------------------

    #[test]
    fn plus_k_true_sets_kernel_poll() {
        let args = parse("+K true\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.kernel_poll, Some(true));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_k_false_sets_kernel_poll() {
        let args = parse("+K false\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.kernel_poll, Some(false));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_k_invalid_value_pushes_to_unknown() {
        let args = parse("+K maybe\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.kernel_poll, None);
        assert!(unknown.contains(&"+K".to_string()));
    }

    // -- +stbt / +sbt (scheduler_bind_type) -----------------------------------

    #[test]
    fn plus_stbt_spread_sets_bind_type() {
        use crate::SchedulerBindType;
        let args = parse("+stbt s\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Spread));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_stbt_unbound_sets_bind_type() {
        use crate::SchedulerBindType;
        let args = parse("+stbt u\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Unbound));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_sbt_processor_spread_sets_bind_type() {
        use crate::SchedulerBindType;
        let args = parse("+sbt ps\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(
            flags.scheduler_bind_type,
            Some(SchedulerBindType::ProcessorSpread)
        );
        assert!(unknown.is_empty());
    }

    #[test]
    fn glued_plus_sbt_unbound_sets_bind_type() {
        use crate::SchedulerBindType;
        let args = parse("+sbtu\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Unbound));
        assert!(unknown.is_empty());
    }

    #[test]
    fn glued_plus_stbt_unbound_sets_bind_type() {
        use crate::SchedulerBindType;
        let args = parse("+stbtu\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Unbound));
        assert!(unknown.is_empty());
    }

    #[test]
    fn glued_plus_sbt_invalid_value_pushes_to_unknown() {
        let args = parse("+sbtx\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, None);
        assert!(unknown.contains(&"+sbtx".to_string()));
    }

    #[test]
    fn plus_stbt_all_variants_parse() {
        use crate::SchedulerBindType;
        let cases = [
            ("u", SchedulerBindType::Unbound),
            ("db", SchedulerBindType::DefaultBind),
            ("s", SchedulerBindType::Spread),
            ("ps", SchedulerBindType::ProcessorSpread),
            ("ts", SchedulerBindType::ThreadSpread),
            ("tnnps", SchedulerBindType::ThreadNoNodeProcessorSpread),
            ("nnps", SchedulerBindType::NoNodeProcessorSpread),
            ("nnts", SchedulerBindType::NoNodeThreadSpread),
            ("ns", SchedulerBindType::NoSpread),
        ];
        for (input, expected) in cases {
            let src = format!("+stbt {input}\n");
            let args = parse(&src);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(
                flags.scheduler_bind_type,
                Some(expected),
                "+stbt {input} should parse"
            );
            assert!(unknown.is_empty(), "+stbt {input} should not be unknown");
        }
    }

    #[test]
    fn recognized_vm_flags_constant_covers_all_match_arms() {
        // Smoke test: every flag that parse_vm_flags handles must appear in
        // RECOGNIZED_VM_FLAGS. Parse a vm.args containing each known flag and
        // confirm the unknown list is empty for all of them.
        let sample = "\
            +D\n\
            +P 1024\n\
            +Q 1024\n\
            +S 4\n\
            +t 1048576\n\
            +A 10\n\
            +e 2048\n\
            +zdbbl 8192\n\
            +Bd\n\
            +Bi\n\
            +Bc\n\
            +W w\n\
            +K true\n\
            +stbt s\n\
            +sbt s\n\
            +fnl\n\
            +fnu\n\
            +fna\n\
            +pc unicode\n\
            +C multi_time_warp\n\
        ";
        let args = parse(sample);
        let (_flags, unknown) = parse_vm_flags(&args);
        assert!(
            unknown.is_empty(),
            "all RECOGNIZED_VM_FLAGS must parse without entering unknown: {unknown:?}"
        );
    }

    #[test]
    fn debugger_mode_is_disabled_by_default_and_enabled_by_exact_plus_d() {
        let (default, unknown) = parse_vm_flags(&parse(""));
        assert!(!default.debugger_enabled);
        assert!(unknown.is_empty());

        let (enabled, unknown) = parse_vm_flags(&parse("+D\n"));
        assert!(enabled.debugger_enabled);
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_stbt_invalid_value_pushes_to_unknown() {
        let args = parse("+stbt bogustype\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, None);
        assert!(unknown.contains(&"+stbt".to_string()));
    }

    // -- +fnl / +fnu / +fna (filename_encoding) -------------------------------

    #[test]
    fn plus_fn_absent_filename_encoding_is_none() {
        let args = parse("-name n@h\n");
        let (flags, _) = parse_vm_flags(&args);
        assert_eq!(flags.filename_encoding, None);
    }

    #[test]
    fn plus_fnl_wires_to_latin1() {
        let args = parse("+fnl\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.filename_encoding, Some(FilenameEncoding::Latin1));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_fnu_wires_to_utf8() {
        let args = parse("+fnu\n");
        let (flags, _) = parse_vm_flags(&args);
        assert_eq!(flags.filename_encoding, Some(FilenameEncoding::Utf8));
    }

    #[test]
    fn plus_fna_wires_to_auto() {
        let args = parse("+fna\n");
        let (flags, _) = parse_vm_flags(&args);
        assert_eq!(flags.filename_encoding, Some(FilenameEncoding::Auto));
    }

    #[test]
    fn plus_fn_warning_mode_suffix_is_carried() {
        // OTP's glued `w|i|e` warning-mode suffix selects how a wrongly-coded
        // filename is reported (`erl_init.c` `case 'f':`); DREAM carries the
        // resolved mode alongside the base encoding. The default (no suffix) is
        // `w` (warning), matching `erl_init.c`'s
        // `warning_type = ERL_FILENAME_WARNING_WARNING`.
        use crate::FilenameWarningMode::{Error, Ignore, Warning};
        for (flag, want_enc, want_mode) in [
            ("+fnu\n", FilenameEncoding::Utf8, Warning),
            ("+fnuw\n", FilenameEncoding::Utf8, Warning),
            ("+fnui\n", FilenameEncoding::Utf8, Ignore),
            ("+fnue\n", FilenameEncoding::Utf8, Error),
            ("+fna\n", FilenameEncoding::Auto, Warning),
            ("+fnaw\n", FilenameEncoding::Auto, Warning),
            ("+fnai\n", FilenameEncoding::Auto, Ignore),
            ("+fnae\n", FilenameEncoding::Auto, Error),
        ] {
            let args = parse(flag);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(
                flags.filename_encoding,
                Some(want_enc),
                "flag {flag:?} should resolve to {want_enc:?}"
            );
            assert_eq!(
                flags.filename_warning_mode,
                Some(want_mode),
                "flag {flag:?} should carry warning mode {want_mode:?}"
            );
            assert!(unknown.is_empty(), "flag {flag:?} should be recognised");
        }
    }

    #[test]
    fn plus_fn_bad_encoding_pushes_to_unknown() {
        // `+fnz` is not l/u/a; `+fnl x` has a stray arg. Both are rejected by
        // OTP (`erts_usage()`); DREAM downgrades to the unknown-flag warning.
        let args = parse("+fnz\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.filename_encoding, None);
        assert_eq!(flags.filename_warning_mode, None);
        assert!(unknown.contains(&"+fnz".to_string()));
    }

    #[test]
    fn plus_fnu_bad_warning_suffix_pushes_to_unknown() {
        // A `u`/`a` base with a suffix that is not `w|i|e` is rejected: OTP's
        // `case 'u':`/`case 'a':` default arm prints "bad type of warnings ..."
        // and `erts_usage()`-aborts (verified vs OTP 29.0.5: `erl +fnuz` ->
        // "bad type of warnings for wrongly coded filename: z"). DREAM downgrades
        // the abort to the unrecognised-flag warning.
        let args = parse("+fnuz\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.filename_encoding, None);
        assert_eq!(flags.filename_warning_mode, None);
        assert!(unknown.contains(&"+fnuz".to_string()));
    }

    #[test]
    fn plus_fnl_carries_no_warning_mode_and_ignores_trailing() {
        // Latin-1 has no wrongly-coded concept: OTP's `case 'l':` sets the
        // encoding WITHOUT reading a suffix and ignores any trailing characters
        // (verified vs OTP 29.0.5: `erl +fnl`, `+fnlw`, `+fnlx` all report
        // `latin1`). DREAM matches: the base is Latin1 and no warning mode is
        // carried (the channel is irrelevant for latin1).
        for flag in ["+fnl\n", "+fnlw\n", "+fnlx\n"] {
            let args = parse(flag);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(
                flags.filename_encoding,
                Some(FilenameEncoding::Latin1),
                "flag {flag:?} should resolve to latin1"
            );
            assert_eq!(
                flags.filename_warning_mode, None,
                "latin1 carries no warning mode for {flag:?}"
            );
            assert!(unknown.is_empty(), "flag {flag:?} should be recognised");
        }
    }

    // -- +pc latin1|unicode (printable_range) ---------------------------------

    #[test]
    fn plus_pc_absent_printable_range_is_none() {
        let args = parse("-name n@h\n");
        let (flags, _) = parse_vm_flags(&args);
        assert_eq!(flags.printable_range, None);
    }

    #[test]
    fn plus_pc_unicode_wires_to_unicode() {
        let args = parse("+pc unicode\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.printable_range, Some(PrintableRange::Unicode));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_pc_latin1_wires_to_latin1() {
        let args = parse("+pc latin1\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.printable_range, Some(PrintableRange::Latin1));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_pc_glued_values_wire_through() {
        for (input, expected) in [
            ("+pclatin1\n", PrintableRange::Latin1),
            ("+pcunicode\n", PrintableRange::Unicode),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(input));
            assert_eq!(flags.printable_range, Some(expected), "input {input:?}");
            assert!(unknown.is_empty(), "input {input:?}");
        }
    }

    #[test]
    fn plus_pc_bad_or_missing_value_pushes_to_unknown() {
        // An unrecognised range word (or no value at all) is rejected -- OTP
        // aborts; DREAM downgrades to the unknown-flag warning.
        for input in ["+pc bogus\n", "+pc\n"] {
            let args = parse(input);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(flags.printable_range, None, "input {input:?}");
            assert!(unknown.contains(&"+pc".to_string()), "input {input:?}");
        }
    }

    // -- +C no_time_warp|single_time_warp|multi_time_warp (time_warp_mode) -----

    #[test]
    fn plus_c_absent_time_warp_mode_is_none() {
        // Absent means the daemon leaves OTP 29's default (multi_time_warp) in
        // place; parse_vm_flags reports None, not the default.
        let args = parse("-name n@h\n");
        let (flags, _) = parse_vm_flags(&args);
        assert_eq!(flags.time_warp_mode, None);
    }

    #[test]
    fn plus_c_each_mode_wires_through() {
        for (input, expected) in [
            ("+C no_time_warp\n", TimeWarpMode::NoTimeWarp),
            ("+C single_time_warp\n", TimeWarpMode::SingleTimeWarp),
            ("+C multi_time_warp\n", TimeWarpMode::MultiTimeWarp),
        ] {
            let args = parse(input);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(flags.time_warp_mode, Some(expected), "input {input:?}");
            assert!(unknown.is_empty(), "input {input:?}");
        }
    }

    #[test]
    fn plus_c_glued_modes_wire_through() {
        for (input, expected) in [
            ("+Cno_time_warp\n", TimeWarpMode::NoTimeWarp),
            ("+Csingle_time_warp\n", TimeWarpMode::SingleTimeWarp),
            ("+Cmulti_time_warp\n", TimeWarpMode::MultiTimeWarp),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(input));
            assert_eq!(flags.time_warp_mode, Some(expected), "input {input:?}");
            assert!(unknown.is_empty(), "input {input:?}");
        }
    }

    #[test]
    fn plus_c_bad_or_missing_value_pushes_to_unknown() {
        // A `+C bogus` typo (or no value) is rejected -- OTP aborts with
        // "Invalid time warp mode"; DREAM downgrades to the unknown-flag warning
        // (a hard error under DREAM_STRICT_VM_FLAGS), consistent with +pc / +W.
        for input in ["+C bogus\n", "+C\n"] {
            let args = parse(input);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(flags.time_warp_mode, None, "input {input:?}");
            assert!(unknown.contains(&"+C".to_string()), "input {input:?}");
        }
    }

    // -- -mode interactive|embedded (#104) ------------------------------------

    #[test]
    fn mode_interactive_projects_to_cli_overrides() {
        let args = parse("-name n@h\n-mode interactive\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.boot_mode, Some(BootMode::Interactive));
    }

    #[test]
    fn mode_embedded_projects_to_cli_overrides() {
        let args = parse("-mode embedded\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.boot_mode, Some(BootMode::Embedded));
    }

    #[test]
    fn mode_absent_leaves_boot_mode_none() {
        let args = parse("-name n@h\n-setcookie c\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.boot_mode, None);
    }

    #[test]
    fn mode_unknown_value_is_none_in_from_vm_args() {
        // from_vm_args silently treats unknown -mode as None; validation is
        // done separately via validate_mode_flag.
        let args = parse("-mode blastoff\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.boot_mode, None);
    }

    #[test]
    fn validate_mode_flag_accepts_interactive() {
        let args = parse("-mode interactive\n");
        assert!(validate_mode_flag(&args).is_ok());
    }

    #[test]
    fn validate_mode_flag_accepts_embedded() {
        let args = parse("-mode embedded\n");
        assert!(validate_mode_flag(&args).is_ok());
    }

    #[test]
    fn validate_mode_flag_accepts_minimal() {
        // OTP's kernel.erl consumes `-mode minimal` for a minimal supervision
        // tree; it is a valid boot flag, not a BadBootMode.
        let args = parse("-mode minimal\n");
        assert!(validate_mode_flag(&args).is_ok());
    }

    #[test]
    fn minimal_projects_to_cli_overrides() {
        let args = parse("-mode minimal\n");
        let cli = CliOverrides::from_vm_args(&args);
        assert_eq!(cli.boot_mode, Some(BootMode::Minimal));
    }

    #[test]
    fn validate_mode_flag_absent_is_ok() {
        let args = parse("-name n@h\n");
        assert!(validate_mode_flag(&args).is_ok());
    }

    #[test]
    fn validate_mode_flag_unknown_value_is_bad_boot_mode_error() {
        let args = parse("-mode blastoff\n");
        match validate_mode_flag(&args) {
            Err(crate::ConfigError::BadBootMode(v)) => assert_eq!(v, "blastoff"),
            other => panic!("expected BadBootMode, got {other:?}"),
        }
    }

    // ---- epmd_module resolution (OTP net_kernel:epmd_module/0 parity) ----
    //
    // Differential ground truth (mise-pinned OTP 29, verified against
    // `erl ... -eval 'net_kernel:epmd_module()'`):
    //   default            -> erl_epmd
    //   -epmd_module M      -> M
    //   -kernel epmd_module M -> M
    //   both               -> {invalid_configuration, "either -epmd_module or
    //                          kernel epmd_module should be specified, not both"}

    #[test]
    fn epmd_module_absent_resolves_to_none_default_erl_epmd() {
        // Neither source set: OTP's `{undefined, undefined} -> erl_epmd` arm,
        // which `resolve_epmd_module` represents as `None`.
        let args = parse("-name n@h\n");
        assert_eq!(resolve_epmd_module(&args).expect("no conflict"), None);
    }

    #[test]
    fn epmd_module_init_arg_form_resolves() {
        let args = parse("-epmd_module my_custom_epmd\n");
        assert_eq!(
            resolve_epmd_module(&args).expect("no conflict"),
            Some("my_custom_epmd".to_string())
        );
    }

    #[test]
    fn epmd_module_kernel_app_env_form_resolves() {
        // `-kernel Par Val` pair form: `-kernel epmd_module my_kernel_epmd`.
        let args = parse("-kernel epmd_module my_kernel_epmd\n");
        assert_eq!(
            resolve_epmd_module(&args).expect("no conflict"),
            Some("my_kernel_epmd".to_string())
        );
    }

    #[test]
    fn epmd_module_kernel_pair_amongst_other_kernel_pairs_resolves() {
        // A realistic vm.args `-kernel` line carrying several Par/Val pairs; the
        // resolver must pick the epmd_module pair out of the sequence.
        let args = parse("-kernel inet_dist_listen_min 9100 epmd_module my_epmd\n");
        assert_eq!(
            resolve_epmd_module(&args).expect("no conflict"),
            Some("my_epmd".to_string())
        );
    }

    #[test]
    fn epmd_module_both_sources_is_conflict_error() {
        // OTP errors when both `-epmd_module` and `-kernel epmd_module` are set;
        // the DREAM message is byte-identical for a differential match.
        let args = parse("-epmd_module foo\n-kernel epmd_module bar\n");
        match resolve_epmd_module(&args) {
            Err(crate::ConfigError::EpmdModuleConflict) => {}
            other => panic!("expected EpmdModuleConflict, got {other:?}"),
        }
    }

    #[test]
    fn epmd_module_conflict_message_matches_otp() {
        let args = parse("-epmd_module foo\n-kernel epmd_module bar\n");
        let err = resolve_epmd_module(&args).expect_err("conflict");
        assert_eq!(
            err.to_string(),
            "invalid_configuration: either -epmd_module or kernel epmd_module \
             should be specified, not both"
        );
    }
}
