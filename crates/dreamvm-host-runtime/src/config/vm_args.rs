#![forbid(unsafe_code)]
//! `erl` flag parsing and projection.
//!
//! `vm.args` is OTP's release-time argument file: the lines in it are exactly
//! the flags `erl` would otherwise take on its command line (`erl -args_file
//! vm.args`). For DREAM it is the OTP-release-compatibility front door to the
//! same VM knobs `dreamvm.toml` and the CLI flags configure.
//!
//! Because `vm.args` is the command line, its entries feed the precedence
//! chain at the CLI rung: a `-name` in `vm.args` is as authoritative as a
//! `--name` flag. The `-pa`/`-pz` entries are projected to code-path
//! directories through the same code-server resolver; this module projects the
//! remaining VM knobs. When both an explicit CLI flag and a `vm.args` entry
//! are present, the explicit flag wins.
//!
//! OTP's `erl` consults `vm.args` via `-args_file`; `-name`/`-sname` set the
//! node name and `-setcookie` the distribution cookie. Generic `-Name Value`
//! flags are surfaced for callers that need release-specific knobs DREAM does
//! not model as typed fields.

use std::ffi::OsStr;

use erly_release::config::{VmArgs, VmFlag};

use super::{
    BootMode, BreakMode, ConfigError, FilenameEncoding, LaunchOverrides, NodeNameMode,
    NodeTableGcDelay, PrintableRange, SchedulerBindType, SchedulerCountOp, TimeWarpMode,
    VmCoverageMode, VmFlags, WarningMap, substitute_env_vars,
};

const MIN_PROCESS_OR_PORT_LIMIT: i64 = 1_024;
const MAX_PROCESS_OR_PORT_LIMIT: i64 = 134_217_727;
const MAX_DIST_BUFFER_KB: i64 = (i32::MAX as i64) / 1_024;

/// How many of the tokens after a flag OTP's `erlexec` takes as its operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlagArity {
    /// Exactly this many, whatever they look like (`+S -1`).
    Fixed(usize),
    /// One, and only when it is one of these words.
    Conditional(&'static [&'static str]),
    /// Every token up to the next flag.
    Variadic,
}

/// What may follow a flag's name within the same token (`+P4096`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glued {
    /// Nothing: a longer token is a different flag.
    No,
    /// Any operand. [`parse_vm_flags_checked`] reports a bad one.
    Any,
    /// One of these operands.
    OneOf(&'static [&'static str]),
    /// An operand that starts with one of these letters; the emulator reads
    /// only its first character.
    Initial(&'static [char]),
    /// Nothing: the operand is a separate argument, and one of these words.
    /// `erl` exits on any other spelling, and so does
    /// [`parse_vm_flags_checked`].
    Separate(&'static [&'static str]),
}

/// How DREAM treats a flag `erl` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagSupport {
    /// DREAM applies it.
    Supported,
    /// It reaches `init` unchanged, or has no effect on this VM.
    Passthrough,
    /// DREAM does not implement it, and refuses it rather than ignoring it.
    Unsupported,
}

/// One `erl` flag: its operands and DREAM's support for it.
struct VmFlagSpec {
    name: &'static str,
    arity: FlagArity,
    glued: Glued,
    support: FlagSupport,
}

const fn spec(
    name: &'static str,
    arity: FlagArity,
    glued: Glued,
    support: FlagSupport,
) -> VmFlagSpec {
    VmFlagSpec {
        name,
        arity,
        glued,
        support,
    }
}

const ONE: FlagArity = FlagArity::Fixed(1);
const NONE: FlagArity = FlagArity::Fixed(0);
const ON_UNIX: FlagSupport = if cfg!(unix) {
    FlagSupport::Supported
} else {
    FlagSupport::Unsupported
};

/// Flags with operands of their own, or with emulator effects. A name that is a
/// prefix of another comes after it.
const FLAG_SPECS: &[VmFlagSpec] = {
    use FlagArity::{Conditional, Fixed, Variadic};
    use FlagSupport::{Passthrough, Supported, Unsupported};
    use Glued::{Any, Initial, No, OneOf, Separate};
    &[
        spec("+SDPcpu", ONE, Any, Supported),
        spec("+SDcpu", ONE, Any, Supported),
        spec("+SDio", ONE, Any, Supported),
        spec("+SP", ONE, Any, Supported),
        spec("+S", ONE, Any, Supported),
        spec("+P", ONE, Any, Supported),
        spec("+Q", ONE, Any, Supported),
        spec("+t", ONE, Any, Supported),
        spec("+A", ONE, Any, Supported),
        // `+ec` compresses every ETS table.
        spec("+ec", NONE, No, Unsupported),
        spec("+e", ONE, Any, Supported),
        spec("+zdbbl", ONE, Any, Supported),
        spec("+zdntgc", ONE, Any, Supported),
        spec("+stbt", ONE, Any, Supported),
        spec("+sbt", ONE, Any, Supported),
        spec("+B", Conditional(&["c", "d", "i"]), Any, Supported),
        spec("+K", ONE, OneOf(&["true", "false"]), Supported),
        spec("+W", ONE, Initial(&['w', 'e', 'i']), Supported),
        spec("+pc", ONE, OneOf(&["latin1", "unicode"]), Supported),
        spec(
            "+C",
            ONE,
            OneOf(&["no_time_warp", "single_time_warp", "multi_time_warp"]),
            Supported,
        ),
        spec(
            "+fn",
            NONE,
            OneOf(&["l", "u", "uw", "ui", "ue", "a", "aw", "ai", "ae"]),
            Supported,
        ),
        spec("+JPcover", ONE, Any, Supported),
        spec("+Dibpl", ONE, Separate(&["true", "false"]), Supported),
        spec("+Di", ONE, No, Unsupported),
        spec("+D", NONE, No, Supported),
        spec("+J", ONE, No, Unsupported),
        spec("+IOPt", ONE, No, Unsupported),
        spec("+IOPp", ONE, No, Unsupported),
        spec("+IOt", ONE, No, Unsupported),
        spec("+IOp", ONE, No, Unsupported),
        spec("+IOs", ONE, No, Unsupported),
        spec("+a", ONE, No, Unsupported),
        spec("+i", ONE, No, Unsupported),
        spec("+n", ONE, No, Unsupported),
        spec("+T", ONE, No, Unsupported),
        spec("+R", ONE, No, Unsupported),
        spec("-env", Fixed(2), No, Passthrough),
        spec("-name", ONE, No, Passthrough),
        spec("-sname", ONE, No, Passthrough),
        spec("-proto_dist", ONE, No, Passthrough),
        spec("-start_epmd", ONE, No, Passthrough),
        spec("-emu_type", ONE, No, Passthrough),
        spec("-emu_flavor", ONE, No, Passthrough),
        spec("-boot", ONE, No, Passthrough),
        spec("-epmd", ONE, No, ON_UNIX),
        spec("-config", Variadic, No, Passthrough),
        spec("-configfd", Variadic, No, ON_UNIX),
        spec(
            "-smp",
            Conditional(&["auto", "enable", "disable"]),
            No,
            Passthrough,
        ),
        spec("-man", NONE, No, Supported),
    ]
};

/// Flags that `init` or DREAM's launcher reads, and which `erlexec` forwards
/// without operands of its own.
const INIT_FLAGS: &[&str] = &[
    "-boot_var",
    "-mode",
    "-noshell",
    "-noinput",
    "-nouser",
    "-oldshell",
    "-user",
    "-extra",
    "-s",
    "-run",
    "-eval",
    "-setcookie",
    "-pa",
    "-pz",
    "-path",
    "-root",
    "-bindir",
    "-progname",
    "-home",
    "-remsh",
    "-hidden",
    "-dist_listen",
    "-connect_all",
    "-kernel",
    "-stdlib",
    "-elixir_root",
    "-heart",
    "-make",
    "-compile",
    "-S",
    "-master",
    "-no_epmd",
    "-origin",
    "-smpenable",
    "-smpauto",
    "-nohup",
    "-detached",
];

/// Launcher flags whose OTP behaviour DREAM does not reproduce. OTP itself
/// refuses `-smpdisable`.
const UNSUPPORTED_FLAGS: &[&str] = &[
    "-version",
    "-emu_args",
    "-emu_args_exit",
    "-emu_name_exit",
    "-emu_qouted_cmd_exit",
    "-smpdisable",
];

/// Emulator tuning flags DREAM ignores with a warning, but whose operand must
/// not be taken for something else: the `plus*_val_switches` of `erlexec.c`.
const TUNING_FLAGS: &[(&str, &[&str])] = &[
    (
        "+h",
        &[
            "", "ms", "mbs", "pds", "max", "maxk", "maxel", "maxib", "mqd",
        ],
    ),
    ("+p", &["ad"]),
    ("+r", &["g"]),
    (
        "+s",
        &[
            "bwtdcpu", "bwtdio", "bwt", "cl", "ct", "ecio", "fwi", "wct", "wtdcpu", "wtdio", "wt",
            "ws", "ss", "ssdcpu", "ssdio", "pp", "ub",
        ],
    ),
    ("+z", &["ebwt", "osrl", "hft"]),
    (
        "+M",
        &[
            "ea", "umadtn", "ummc", "uycs", "usac", "im", "is", "lpm", "Mamcbf", "Mrmcbf", "Mmcs",
            "Mscs", "Mscrfsd", "Msco", "Mscrpm", "Mlp", "Ye", "Ym", "Ytp", "Ytt", "Iscs", "Xscs",
            "dai",
        ],
    ),
];

/// `+M` switches that follow an allocator letter, and those letters.
const ALLOCATORS: &str = "uBIDEFHLRSTZ";
const ALLOCATOR_SWITCHES: &[&str] = &[
    "as", "asbcst", "atags", "acul", "acnl", "acfml", "acful", "cp", "e", "t", "lmbcs", "mbcgs",
    "mbsd", "mmbcs", "mmmbc", "mmsbc", "msbclt", "ramv", "rmbcmt", "rsbcmt", "rsbcst", "sbct",
    "smbcs",
];

/// The registry entry for `token`, and the operand glued to its name, if any.
fn flag_spec(token: &str) -> Option<(&'static VmFlagSpec, Option<&str>)> {
    FLAG_SPECS.iter().find_map(|spec| {
        let rest = token.strip_prefix(spec.name)?;
        match spec.glued {
            _ if rest.is_empty() => Some((spec, None)),
            Glued::No => None,
            Glued::Any | Glued::OneOf(_) | Glued::Initial(_) | Glued::Separate(_) => {
                Some((spec, Some(rest)))
            }
        }
    })
}

/// DREAM's support for the flag `token`, or `None` for one `erl` does not
/// define: an application's own flag, or a misspelled one.
#[must_use]
pub fn vm_flag_support(token: &str) -> Option<FlagSupport> {
    if INIT_FLAGS.contains(&token) {
        return Some(FlagSupport::Passthrough);
    }
    if UNSUPPORTED_FLAGS.contains(&token) {
        return Some(FlagSupport::Unsupported);
    }
    let (spec, operand) = flag_spec(token)?;
    match (spec.glued, operand) {
        (Glued::OneOf(words), Some(word)) if !words.contains(&word) => {
            Some(FlagSupport::Unsupported)
        }
        (Glued::Initial(letters), Some(word))
            if !word.chars().next().is_some_and(|c| letters.contains(&c)) =>
        {
            Some(FlagSupport::Unsupported)
        }
        // A bare `+fn` selects nothing.
        (Glued::OneOf(_), None) if spec.arity == NONE => None,
        _ => Some(spec.support),
    }
}

/// How many tokens after `tokens[index]` belong to it on an `erl` command line.
///
/// No operand crosses `--`, which separates one source of flags from the next.
#[must_use]
pub fn launcher_operand_count(tokens: &[impl AsRef<OsStr>], index: usize) -> usize {
    let mut rest = tokens[index + 1..].iter().map(AsRef::as_ref);
    match launcher_arity(tokens[index].as_ref()) {
        FlagArity::Fixed(count) => rest.take(count).take_while(|word| *word != "--").count(),
        FlagArity::Conditional(words) => usize::from(
            rest.next()
                .is_some_and(|next| words.iter().any(|word| next == *word)),
        ),
        FlagArity::Variadic => rest.take_while(|word| !is_flag_token(word)).count(),
    }
}

/// Whether `token` starts an `erl` flag.
#[must_use]
pub fn is_flag_token(token: &OsStr) -> bool {
    matches!(token.as_encoded_bytes().first(), Some(b'-' | b'+'))
}

/// Whether DREAM reads the operands of `flag` as text. Those of every other
/// flag are paths or belong to the program, and stay native strings.
#[must_use]
pub fn flag_operands_are_text(flag: &str) -> bool {
    const TEXT_FLAGS: &[&str] = &[
        "-name",
        "-sname",
        "-setcookie",
        "-mode",
        "-kernel",
        "-stdlib",
        "-configfd",
        "-epmd",
        "-epmd_module",
        "-start_epmd",
        "-emu_type",
        "-emu_flavor",
        "-proto_dist",
        "-dist_listen",
        "-elixir_root",
    ];
    flag.starts_with('+') || TEXT_FLAGS.contains(&flag)
}

/// Whether the flag at `tokens[index]` lacks an operand `erl` requires.
#[must_use]
pub fn launcher_operand_missing(tokens: &[impl AsRef<OsStr>], index: usize) -> bool {
    matches!(
        launcher_arity(tokens[index].as_ref()),
        FlagArity::Fixed(count) if launcher_operand_count(tokens, index) < count
    )
}

fn launcher_arity(token: &OsStr) -> FlagArity {
    let token = token.to_str().unwrap_or_default();
    match flag_spec(token) {
        Some((spec, None)) => spec.arity,
        Some((spec, _)) if matches!(spec.glued, Glued::Separate(_)) => spec.arity,
        None if takes_tuning_operand(token) => ONE,
        _ => NONE,
    }
}

fn takes_tuning_operand(token: &str) -> bool {
    let listed = TUNING_FLAGS.iter().any(|(family, switches)| {
        token
            .strip_prefix(family)
            .is_some_and(|switch| switches.contains(&switch))
    });
    listed
        || token.starts_with("+J")
        || token.starts_with("+Di")
        || token.strip_prefix("+M").is_some_and(|switch| {
            switch
                .strip_prefix(|letter| ALLOCATORS.contains(letter))
                .is_some_and(|switch| ALLOCATOR_SWITCHES.contains(&switch))
        })
}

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
    let no_cookie = || {
        args.flags_named("-nocookie")
            .next()
            .map(|_| "nocookie".to_owned())
    };
    let mut ours = args
        .flags_named("-setcookie")
        .filter(|flag| flag.args.len() <= 1);
    let Some(first) = ours.next() else {
        return no_cookie();
    };
    if ours.next().is_some() {
        return no_cookie();
    }
    // A sole argument is an authentication atom even when empty. A bare
    // occurrence falls back through init_no_setcookie, including -nocookie.
    first.text(0).map(str::to_owned).or_else(no_cookie)
}

/// The node name OTP's kernel takes from the flags, as written, and its domain.
///
/// `erl_distribution:start_link/0` tries `-sname`, then `-name`. Of each it
/// reads only the first occurrence, which counts when it has exactly one value:
/// a later occurrence never replaces a malformed first one.
#[must_use]
pub fn launch_node(args: &VmArgs) -> Option<(&str, NodeNameMode)> {
    let first = |name: &str| {
        let flag = args.flags.iter().find(|flag| flag.name == name)?;
        flag.text(0).filter(|_| flag.args.len() == 1)
    };
    first("-sname")
        .map(|node| (node, NodeNameMode::Short))
        .or_else(|| first("-name").map(|node| (node, NodeNameMode::Long)))
}

/// Project the node settings of a complete `erl` flag stream.
///
/// `args` must hold every source of the launch in order (`vm.args`,
/// environment flags, command line): OTP counts `-setcookie` across all of
/// them, so projecting the sources separately would honour a cookie OTP
/// cancels.
///
/// - [`launch_node`] selects the node name. `${VAR}` references in it are
///   substituted from the process environment. An empty name selects none here,
///   and OTP's kernel refuses it at boot.
/// - `-setcookie` follows OTP's multiplicity rule: one occurrence with one
///   value sets this node's cookie, and any other combination acts as though
///   the flag were absent.
/// - The first `-mode` selects the boot mode. An empty one selects
///   interactive mode; an unknown value is left unset for
///   [`validate_mode_flag`] to report.
///
/// Code paths (`-pa`, `-pz`) feed the code server directly, and the log level
/// comes from the `kernel` application environment, so neither appears here.
pub fn project_launch_stream(args: &VmArgs) -> LaunchOverrides {
    let node = launch_node(args)
        .map(|(name, mode)| (substitute_env_vars(name), mode))
        .filter(|(name, _)| !name.is_empty());
    let boot_mode = args
        .flags_named("-mode")
        .next()
        .and_then(|flag| match flag.args.as_slice() {
            [_] => flag.text(0).and_then(BootMode::parse),
            _ => Some(BootMode::Interactive),
        });
    LaunchOverrides {
        node,
        cookie: our_cookie(args),
        boot_mode,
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
/// | `+B` / `+BX` | `break_mode`      | `c`, `d`, `i`, or none   |
/// | `+W` / `+WVALUE` | `warning_map` | `w`, `e`, or `i` |
/// | `+K` / `+KVALUE` | `kernel_poll` | `true` or `false`        |
/// | `+Dibpl` | `debugger_line_breakpoints` | `true` or `false` |
/// | `+JPcover` / `+JPcoverVALUE` | `coverage_mode` | `true`, `false`, `function`, `function_counters`, `line`, `line_counters` |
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
/// Unlike [`parse_vm_flags`], this rejects a missing, malformed or out-of-range
/// value of a flag that sets a limit, the scheduler topology, the break handler
/// or the bind type. OTP exits through its usage path for these; silently
/// selecting a default could start a materially different node.
///
/// Numbers follow OTP's C parsing: leading whitespace and a sign are accepted,
/// and anything after the digits is ignored (`+P 4096x` means 4096).
///
/// # Errors
///
/// Returns [`ConfigError::BadVmFlag`] for the first such flag. Unrecognised
/// flags remain in the returned list, not the error.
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

// OTP's `erl_init.c` ends in its usage message for an operand of these flags
// that it does not know, whether glued to the flag or separate.
const WARNING_MAP_EXPECTED: &str = "w, e, or i";
const PRINTABLE_RANGE_EXPECTED: &str = "latin1 or unicode";
const TIME_WARP_EXPECTED: &str = "no_time_warp, single_time_warp, or multi_time_warp";
const COVERAGE_EXPECTED: &str = "true, false, function, function_counters, line, or line_counters";

/// `operand` of `flag` that OTP refuses; `None` when it has no operand.
fn bad_operand<'a>(
    flag: &'static str,
    operand: impl Into<Option<&'a str>>,
    expected: &'static str,
) -> InvalidVmFlag {
    InvalidVmFlag {
        flag,
        value: operand.into().unwrap_or("<missing>").to_owned(),
        expected,
    }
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
                flag.text(0).unwrap_or("")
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
                None => invalid.push(bad_operand("+W", value, WARNING_MAP_EXPECTED)),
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
                None => invalid.push(bad_operand("+pc", value, PRINTABLE_RANGE_EXPECTED)),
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
                None => invalid.push(bad_operand("+C", value, TIME_WARP_EXPECTED)),
            }
            continue;
        }

        if let Some((name, value)) = numeric_flag_arg(flag) {
            parse_numeric_flag(name, value, &mut flags, &mut invalid);
            continue;
        }

        if let Some((name, strict, value)) = [("+sbt", true), ("+stbt", false)]
            .into_iter()
            .find_map(|(name, strict)| Some((name, strict, flag_value(flag, name)?)))
        {
            match value.and_then(SchedulerBindType::parse) {
                Some(bind_type) => {
                    flags.scheduler_bind_type = Some(bind_type);
                    flags.scheduler_bind_strict = strict;
                }
                None => invalid.push(InvalidVmFlag {
                    flag: name,
                    value: value.unwrap_or("<missing>").to_owned(),
                    expected: "u, ns, ts, ps, s, nnts, nnps, tnnps, or db",
                }),
            }
            continue;
        }

        if let Some(suffix) = flag.name.strip_prefix("+B") {
            let mode = match suffix {
                // A following word that is not a mode belongs to something else.
                "" => Some(
                    flag.text(0)
                        .and_then(break_mode)
                        .unwrap_or(BreakMode::Default),
                ),
                _ => break_mode(suffix),
            };
            match mode {
                Some(mode) => flags.break_mode = Some(mode),
                None => invalid.push(InvalidVmFlag {
                    flag: "+B",
                    value: suffix.to_owned(),
                    expected: "c, d, or i",
                }),
            }
            continue;
        }

        if let Some((spec, glued)) = flag_spec(&flag.name)
            && let Glued::Separate(words) = spec.glued
        {
            // `+Dibpl` is the one flag of this form.
            let value = glued.or(flag.text(0)).unwrap_or("<missing>");
            if glued.is_none() && words.contains(&value) {
                flags.debugger_line_breakpoints = Some(value == "true");
            } else {
                invalid.push(InvalidVmFlag {
                    flag: spec.name,
                    value: value.to_owned(),
                    expected: "true or false as a separate argument",
                });
            }
            continue;
        }

        if let Some(value) = flag
            .name
            .strip_prefix("+K")
            .filter(|value| !value.is_empty())
        {
            match value {
                "true" => flags.kernel_poll = Some(true),
                "false" => flags.kernel_poll = Some(false),
                _ => unknown.push(flag.name.clone()),
            }
            continue;
        }

        if let Some(value) = flag
            .name
            .strip_prefix("+JPcover")
            .filter(|value| !value.is_empty())
        {
            match parse_coverage_mode(value) {
                Some(mode) => flags.coverage_mode = Some(mode),
                None => invalid.push(bad_operand("+JPcover", value, COVERAGE_EXPECTED)),
            }
            continue;
        }

        match flag.name.as_str() {
            "+D" => flags.debugger_enabled = true,
            "+JPcover" => match flag.text(0).and_then(parse_coverage_mode) {
                Some(mode) => flags.coverage_mode = Some(mode),
                None => invalid.push(bad_operand("+JPcover", flag.text(0), COVERAGE_EXPECTED)),
            },
            "+W" => match flag.text(0).and_then(parse_warning_map) {
                Some(warning_map) => flags.warning_map = Some(warning_map),
                None => invalid.push(bad_operand("+W", flag.text(0), WARNING_MAP_EXPECTED)),
            },
            "+K" => match flag.text(0) {
                Some("true") => flags.kernel_poll = Some(true),
                Some("false") => flags.kernel_poll = Some(false),
                _ => unknown.push(flag.name.clone()),
            },
            // `+pc latin1|unicode` -- node-wide printable-character range.
            "+pc" => match flag.text(0).and_then(parse_printable_range) {
                Some(range) => flags.printable_range = Some(range),
                None => invalid.push(bad_operand("+pc", flag.text(0), PRINTABLE_RANGE_EXPECTED)),
            },
            // `+C no_time_warp|single_time_warp|multi_time_warp` selects the
            // node's time-warp mode.
            "+C" => match flag.text(0).and_then(parse_time_warp_mode) {
                Some(mode) => flags.time_warp_mode = Some(mode),
                None => invalid.push(bad_operand("+C", flag.text(0), TIME_WARP_EXPECTED)),
            },
            // Other `+` flags that OTP passes through to the emulator
            // (+R, +T, +M*, +n, +i, +IOt, +IOp, +Di, +J, etc.). Accept and
            // ignore them so a stock `vm.args` from an OTP release does not
            // error out.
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

/// `erl_init.c` selects the warning mode from the first character of the
/// operand, so `+W warning` and `+Werror` behave as `+W w` and `+W e`.
fn parse_warning_map(value: &str) -> Option<WarningMap> {
    match value.chars().next()? {
        'w' => Some(WarningMap::Warning),
        'e' => Some(WarningMap::Error),
        'i' => Some(WarningMap::Info),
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

fn parse_coverage_mode(value: &str) -> Option<VmCoverageMode> {
    match value {
        "true" => Some(VmCoverageMode::LineCounters),
        "false" => Some(VmCoverageMode::None),
        "function" => Some(VmCoverageMode::Function),
        "function_counters" => Some(VmCoverageMode::FunctionCounters),
        "line" => Some(VmCoverageMode::Line),
        "line_counters" => Some(VmCoverageMode::LineCounters),
        _ => None,
    }
}

/// C's `%d`, `atoi` and `strtol` reading of `text`: the number it starts with
/// after optional whitespace and a sign, and the rest.
fn number_prefix(text: &str) -> Option<(i64, &str)> {
    let start = text.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let sign = usize::from(start.starts_with(['-', '+']));
    let digits = start[sign..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(start.len() - sign);
    let (number, rest) = start.split_at(sign + digits);
    Some((number.parse().ok()?, rest))
}

/// The number an OTP emulator flag value starts with. `1024foo` is 1024, as
/// OTP reads it. A value with no leading number, or one that overflows, is
/// `None`.
#[must_use]
pub fn parse_otp_prefix_i64(value: &str) -> Option<i64> {
    number_prefix(value).map(|(number, _)| number)
}

/// OTP's `sscanf(value, "%d:%d")`, then `":%d"`.
fn parse_number_pair(value: &str) -> Option<(Option<i32>, Option<i32>)> {
    let second = |text: &str| -> Option<i32> {
        let (number, _) = number_prefix(text.strip_prefix(':')?)?;
        i32::try_from(number).ok()
    };
    match number_prefix(value) {
        Some((first, rest)) => Some((Some(i32::try_from(first).ok()?), second(rest))),
        None => second(value).map(|number| (None, Some(number))),
    }
}

/// Parse an operand of `+S` or `+SDcpu`: `N`, `N:M`, `N:`, or `:M`.
///
/// Zero and negative values are kept, since they are relative to the host.
fn parse_scheduler_arg(value: &str) -> Option<SchedulerCountOp> {
    parse_number_pair(value).map(|(total, online)| SchedulerCountOp { total, online })
}

/// Parse an operand of `+SP` or `+SDPcpu` into total and online percentages.
///
/// `:P` leaves the total at 100, and `P` or `P:` caps the online half at 100.
/// Negative percentages are refused.
fn parse_scheduler_percentage_arg(value: &str) -> Option<(u32, u32)> {
    let (total, online) = parse_number_pair(value)?;
    let total = u32::try_from(total.unwrap_or(100)).ok()?;
    let online = match online {
        Some(online) => u32::try_from(online).ok()?,
        None => total.min(100),
    };
    Some((total, online))
}

/// The capacity and topology flags, which OTP accepts glued (`+P4096`) or with a
/// separate argument (`+P 4096`), as the canonical flag and its value, if any.
fn numeric_flag_arg(flag: &VmFlag) -> Option<(&'static str, Option<&str>)> {
    if flag.name == "+ec" {
        return None;
    }
    [
        "+SDPcpu", "+SDcpu", "+SDio", "+SP", "+zdbbl", "+P", "+Q", "+S", "+t", "+A", "+e",
    ]
    .into_iter()
    .find_map(|name| Some((name, flag_value(flag, name)?)))
}

fn parse_numeric_flag(
    name: &'static str,
    value: Option<&str>,
    flags: &mut VmFlags,
    invalid: &mut Vec<InvalidVmFlag>,
) {
    let number = value.and_then(parse_otp_prefix_i64);
    let bounded = |min: i64, max: i64| {
        number
            .filter(|n| (min..=max).contains(n))
            .and_then(|n| u64::try_from(n).ok())
    };
    let small = |min: i64, max: i64| bounded(min, max).and_then(|n| u32::try_from(n).ok());
    let table = || bounded(MIN_PROCESS_OR_PORT_LIMIT, MAX_PROCESS_OR_PORT_LIMIT);
    let accepted = match name {
        // OTP's legacy request selects a table implementation, not a
        // capacity. DREAM retains its own representation and prior limit.
        "+P" | "+Q" if value == Some("legacy") => true,
        "+P" => store(&mut flags.max_processes, table()),
        "+Q" => store(&mut flags.max_ports, table()),
        "+zdbbl" => store(
            &mut flags.dist_buf_busy_limit,
            bounded(1, MAX_DIST_BUFFER_KB).map(|kilobytes| kilobytes * 1_024),
        ),
        // The launcher checks the atom limit's own range.
        "+t" => store(&mut flags.atom_table_size, bounded(0, i64::MAX)),
        "+A" => store(&mut flags.async_threads, small(0, 1024)),
        "+e" => store(&mut flags.max_tables, small(0, i64::from(i32::MAX))),
        "+SDio" => store(
            &mut flags.dirty_io_schedulers,
            small(1, 1024).map(|n| n as usize),
        ),
        "+SP" => store(
            &mut flags.scheduler_percentages,
            value.and_then(parse_scheduler_percentage_arg),
        ),
        "+SDPcpu" => store(
            &mut flags.dirty_cpu_percentages,
            value.and_then(parse_scheduler_percentage_arg),
        ),
        // Each occurrence starts from what the one before it left, so the
        // launcher applies them in order once it knows the host's counts.
        "+S" | "+SDcpu" => {
            let op = value.and_then(parse_scheduler_arg);
            if let Some(op) = op {
                if name == "+S" {
                    flags.scheduler_ops.push(op);
                    (flags.schedulers, flags.schedulers_online) = (op.total, op.online);
                } else {
                    flags.dirty_cpu_ops.push(op);
                    flags.dirty_cpu_schedulers = op.total;
                    flags.dirty_cpu_schedulers_online = op.online;
                }
            }
            op.is_some()
        }
        _ => unreachable!("numeric_flag_arg returned an unsupported flag"),
    };
    if !accepted {
        invalid.push(InvalidVmFlag {
            flag: name,
            value: value.unwrap_or("<missing>").to_owned(),
            expected: match name {
                "+P" | "+Q" => "an integer from 1024 to 134217727",
                "+zdbbl" => "an integer from 1 to 2097151 kilobytes",
                "+A" => "an integer from 0 to 1024",
                "+SDio" => "an integer from 1 to 1024",
                "+S" | "+SDcpu" => "N, N:M, N:, or :M",
                "+SP" | "+SDPcpu" => "percentages P, P1:P2, P:, or :P",
                _ => "a non-negative integer",
            },
        });
    }
}

/// Store a parsed value, reporting whether there was one.
fn store<T>(slot: &mut Option<T>, value: Option<T>) -> bool {
    let accepted = value.is_some();
    if accepted {
        *slot = value;
    }
    accepted
}

/// The value of `flag` when it is `name`, whether separate or glued on. The
/// outer `Option` says whether it is; the inner one is `None` for no value.
fn flag_value<'a>(flag: &'a VmFlag, name: &str) -> Option<Option<&'a str>> {
    match flag.name.strip_prefix(name)? {
        "" => Some(flag.text(0)),
        glued => Some(Some(glued)),
    }
}

fn break_mode(word: &str) -> Option<BreakMode> {
    match word {
        "c" => Some(BreakMode::Cooperative),
        "d" => Some(BreakMode::Default),
        "i" => Some(BreakMode::Ignore),
        _ => None,
    }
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
/// # Strict mode (`DREAMVM_STRICT_VM_FLAGS=1`)
///
/// When the `DREAMVM_STRICT_VM_FLAGS` environment variable is set to `1`, the
/// first unknown flag short-circuits with [`ConfigError::UnrecognizedVmFlag`].
/// Use this in CI or pre-flight checks where a typo must be a hard failure.
///
/// The parser returns the names to report; reporting does not classify them.
///
/// OTP's `erlexec.c` emits its own `fprintf(stderr, ...)` warnings on some
/// unknown flags; this is the DREAM equivalent.
///
/// # Errors
///
/// Returns [`ConfigError::UnrecognizedVmFlag`] naming the first entry in
/// `unknown` when `DREAMVM_STRICT_VM_FLAGS=1` is set in the process
/// environment. Otherwise every unknown flag is logged and this always
/// returns `Ok(())`.
pub fn report_unrecognized_vm_flags(unknown: &[String]) -> Result<(), ConfigError> {
    let strict = std::env::var("DREAMVM_STRICT_VM_FLAGS")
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
             (set DREAMVM_STRICT_VM_FLAGS=1 to treat as an error)"
        );
    }
    Ok(())
}

/// Validate the `-mode` flag value in a parsed [`VmArgs`].
///
/// Inspects only the first occurrence. Returns `Ok(())` when it is absent,
/// empty, or carries one recognised value (`interactive`, `embedded`,
/// `minimal`). Returns [`ConfigError::BadBootMode`] for an unrecognised value
/// or multiple values.
///
/// Call this beside [`project_launch_stream`] on the startup path whenever
/// an unrecognised `-mode` should be a hard error rather than a silent default.
/// The validation is split out from the projection so that callers that
/// intentionally accept unknown values (test harnesses, advisory defaults) are
/// not forced to handle the error.
///
/// # Errors
///
/// Returns [`ConfigError::BadBootMode`] when the `-mode` flag is present with
/// a value that is not `interactive`, `embedded`, or `minimal`, or with
/// multiple values.
pub fn validate_mode_flag(args: &VmArgs) -> Result<(), ConfigError> {
    if let Some(flag) = args.flags_named("-mode").next() {
        match flag.args.as_slice() {
            [] => {}
            [_] if flag.text(0).and_then(BootMode::parse).is_some() => {}
            words => {
                let words = words.join(OsStr::new(" "));
                return Err(ConfigError::BadBootMode(
                    words.to_string_lossy().into_owned(),
                ));
            }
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
        .and_then(|f| f.text(0))
}

/// Resolve distribution `epmd_module` from the two launcher argument forms.
///
/// The caller supplies the final kernel application environment value after
/// file and command-line overrides. `args` supplies only the init argument.
/// Non-atom environment values are rejected before checking for a conflict.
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
/// [`project_launch_stream`] projection so the startup path can surface the
/// conflict as a hard error while quiet paths ignore it. The boot path stores
/// the `Ok(Some(_))` / `Ok(None)` result into
/// [`super::DistConfig::epmd_module`].
///
/// # Errors
///
/// Returns [`ConfigError::InvalidEpmdModule`] when the final environment value
/// is not an atom, before checking for [`ConfigError::EpmdModuleConflict`]
/// when both that environment value and an init argument are present.
pub fn resolve_epmd_module(
    args: &VmArgs,
    kernel_module: Option<&erly_etf::Term>,
) -> Result<Option<String>, ConfigError> {
    let kernel_module = match kernel_module {
        Some(erly_etf::Term::Atom(module)) => Some(module.as_str().to_owned()),
        Some(value) => {
            let found = erly_release::config::describe_redacted_term(value);
            return Err(ConfigError::InvalidEpmdModule(found));
        }
        None => None,
    };

    // `-epmd_module Mod`: the init-argument form; first occurrence wins.
    // `init:get_argument(epmd_module)` yields `{ok, [[Mod | _] | _]}` only when
    // the first occurrence carries a value; a later occurrence never fills in
    // for an empty first one.
    let arg_module = args
        .flags_named("-epmd_module")
        .next()
        .and_then(|f| f.text(0).map(str::to_owned));

    match (kernel_module, arg_module) {
        (Some(_), Some(_)) => Err(ConfigError::EpmdModuleConflict),
        (Some(m), None) | (None, Some(m)) => Ok(Some(m)),
        (None, None) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_release::config::parse_vm_args;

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
        for source in ["+SDcpu 1", "+SDcpu1"] {
            let (flags, unknown) = parse_vm_flags_checked(&parse(source)).unwrap();
            assert_eq!(flags.dirty_cpu_schedulers, Some(1), "{source}");
            assert_eq!(flags.dirty_cpu_schedulers_online, None, "{source}");
            assert!(unknown.is_empty(), "{source}");
        }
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
            project_launch_stream(&args).boot_mode,
            Some(BootMode::Interactive)
        );
        assert!(validate_mode_flag(&args).is_ok());
        let args = parse("-mode embedded extra\n");
        assert_ne!(
            project_launch_stream(&args).boot_mode,
            Some(BootMode::Embedded)
        );
        assert!(validate_mode_flag(&args).is_err());
    }

    #[test]
    fn name_and_setcookie_project_to_overrides() {
        let args = parse("-name dream@host\n-setcookie s3cret\n");
        let cli = project_launch_stream(&args);
        assert_eq!(
            cli.node,
            Some(("dream@host".to_owned(), NodeNameMode::Long))
        );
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
        assert_eq!(project_launch_stream(&args).cookie, None);
    }

    #[test]
    fn differing_duplicate_setcookie_also_cancels() {
        let args = parse("-setcookie first\n-setcookie second\n");
        assert_eq!(project_launch_stream(&args).cookie, None);
    }

    #[test]
    fn explicit_empty_cookie_is_not_an_absent_argument() {
        let args = parse("-setcookie \"\"\n");
        assert_eq!(project_launch_stream(&args).cookie.as_deref(), Some(""));
    }

    #[test]
    fn nocookie_is_a_distinct_fallback_atom() {
        for text in [
            "-nocookie\n",
            "-nocookie\n-setcookie\n",
            "-nocookie\n-setcookie first\n-setcookie second\n",
        ] {
            assert_eq!(
                project_launch_stream(&parse(text)).cookie.as_deref(),
                Some("nocookie")
            );
        }
        assert_eq!(
            project_launch_stream(&parse("-nocookie\n-setcookie \"\"\n"))
                .cookie
                .as_deref(),
            Some("")
        );
    }

    /// An arity-2 occurrence names ANOTHER node's cookie. OTP collects those
    /// separately, so one sitting beside our own must not make our own look
    /// like a duplicate and cancel it.
    #[test]
    fn per_node_setcookie_does_not_cancel_our_own() {
        let args = parse("-setcookie ours\n-setcookie other@host theirs\n");
        assert_eq!(project_launch_stream(&args).cookie.as_deref(), Some("ours"));
    }

    /// A bare `-setcookie` with no value is an arity-0 occurrence: OTP counts
    /// it, so it cancels a real one just as a second value would.
    #[test]
    fn bare_setcookie_cancels_a_real_one() {
        let args = parse("-setcookie\n-setcookie ours\n");
        assert_eq!(project_launch_stream(&args).cookie, None);
    }

    #[test]
    fn sname_is_accepted_as_node() {
        let args = parse("-sname dream\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.node, Some(("dream".to_owned(), NodeNameMode::Short)));
    }

    #[test]
    fn sname_takes_precedence_over_name_when_name_appears_first() {
        let args = parse("-name long@host\n-sname short\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.node, Some(("short".to_owned(), NodeNameMode::Short)));
    }

    #[test]
    fn sname_takes_precedence_over_name_when_sname_appears_first() {
        let args = parse("-sname short\n-name long@host\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.node, Some(("short".to_owned(), NodeNameMode::Short)));
    }

    #[test]
    fn first_value_of_the_selected_node_name_form_wins() {
        let sname = project_launch_stream(&parse("-sname first\n-sname second\n"));
        assert_eq!(sname.node, Some(("first".to_owned(), NodeNameMode::Short)));

        let name = project_launch_stream(&parse("-name first@host\n-name second@host\n"));
        assert_eq!(
            name.node,
            Some(("first@host".to_owned(), NodeNameMode::Long))
        );
    }

    #[test]
    fn a_malformed_first_node_name_is_not_replaced_by_a_later_one() {
        for flags in [
            "-sname a b\n-sname c\n",
            "-sname\n-sname c\n",
            "-sname \"\"\n-name c@h\n",
        ] {
            assert_eq!(project_launch_stream(&parse(flags)).node, None, "{flags}");
        }
        assert_eq!(
            project_launch_stream(&parse("-sname a b\n-name c@h\n")).node,
            Some(("c@h".to_owned(), NodeNameMode::Long))
        );
    }

    #[test]
    fn absent_flags_yield_none() {
        let args = parse("-noshell\n+P 1048576\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.node, None);
        assert_eq!(cli.cookie, None);
    }

    #[test]
    fn generic_flag_value_is_accessible() {
        let args = parse("-proto_dist inet_tls\n");
        assert_eq!(vm_arg_value(&args, "-proto_dist"), Some("inet_tls"));
        assert_eq!(vm_arg_value(&args, "-missing"), None);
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
    fn numeric_flags_read_the_number_their_value_starts_with() {
        for (value, total, online) in [
            ("4foo", Some(4), None),
            ("4:nope", Some(4), None),
            ("4:2:1", Some(4), Some(2)),
        ] {
            let args = parse(&format!("+S {value}\n"));
            let (flags, _) = parse_vm_flags_checked(&args).expect(value);
            assert_eq!(flags.scheduler_ops, [SchedulerCountOp { total, online }]);
        }
        let (flags, _) = parse_vm_flags_checked(&parse("+P 2000x\n+Q +3000\n+A7.5\n")).unwrap();
        assert_eq!(flags.max_processes, Some(2000));
        assert_eq!(flags.max_ports, Some(3000));
        assert_eq!(flags.async_threads, Some(7));

        for source in [
            "+S :\n",
            "+S nope\n",
            "+S\n",
            "+S 99999999999\n",
            "+SDcpu x\n",
            "+SP -1\n",
            "+P x2000\n",
            "+A -1\n",
            "+e 99999999999999999999\n",
        ] {
            assert!(
                matches!(
                    parse_vm_flags_checked(&parse(source)),
                    Err(ConfigError::BadVmFlag { .. })
                ),
                "source: {source:?}"
            );
        }
    }

    #[test]
    fn repeated_scheduler_flags_are_kept_in_order() {
        let (flags, _) = parse_vm_flags_checked(&parse("+S 8:2\n+SDcpu 4\n+S -1\n")).unwrap();
        let op = |total, online| SchedulerCountOp { total, online };
        assert_eq!(
            flags.scheduler_ops,
            [op(Some(8), Some(2)), op(Some(-1), None)]
        );
        assert_eq!(flags.dirty_cpu_ops, [op(Some(4), None)]);
    }

    #[test]
    fn break_mode_takes_only_its_own_letters() {
        for (source, mode) in [
            ("+B\n", BreakMode::Default),
            ("+B i\n", BreakMode::Ignore),
            ("+Bc\n", BreakMode::Cooperative),
            ("+Bd\n", BreakMode::Default),
        ] {
            let (flags, unknown) = parse_vm_flags_checked(&parse(source)).expect(source);
            assert_eq!(flags.break_mode, Some(mode), "{source:?}");
            assert!(unknown.is_empty(), "{source:?}");
        }
        assert!(parse_vm_flags_checked(&parse("+Bx\n")).is_err());
    }

    #[test]
    fn launcher_operands_follow_erlexec() {
        let count = |line: &str| {
            let tokens: Vec<String> = line.split(' ').map(str::to_owned).collect();
            launcher_operand_count(&tokens, 0)
        };
        for (line, expected) in [
            ("+S -1 x", 1),
            ("+S4 x", 0),
            ("+P --", 0),
            ("+B i", 1),
            ("+B x", 0),
            ("+Dibpl true", 1),
            ("+K true", 1),
            ("+ec 1", 0),
            ("+hms 233", 1),
            ("+MBas aobf", 1),
            ("+MMmcs 30", 1),
            ("+MBe true", 1),
            ("+Mfoo x", 0),
            ("-env A B C", 2),
            ("-env A --", 1),
            ("-name -x", 1),
            ("-smp enable", 1),
            ("-smp x", 0),
            ("-config a b -x", 2),
            ("-foo a", 0),
        ] {
            assert_eq!(count(line), expected, "{line}");
        }
    }

    #[test]
    fn flag_support_separates_dreams_flags_from_unknown_ones() {
        use FlagSupport::{Passthrough, Supported, Unsupported};
        for (flag, expected) in [
            ("+P4096", Some(Supported)),
            ("+Pbad", Some(Supported)),
            ("+Sgarbage", Some(Supported)),
            ("+sbtu", Some(Supported)),
            ("+Ktrue", Some(Supported)),
            ("+Kmaybe", Some(Unsupported)),
            ("+Wx", Some(Unsupported)),
            ("+fnu", Some(Supported)),
            ("+ec", Some(Unsupported)),
            ("+R", Some(Unsupported)),
            ("+hms", None),
            ("+ZZfuture", None),
            ("-noshell", Some(Passthrough)),
            ("-emu_args", Some(Unsupported)),
            ("-myapp", None),
        ] {
            assert_eq!(vm_flag_support(flag), expected, "{flag}");
        }
    }

    #[test]
    fn plus_sdio_sets_dirty_io_schedulers() {
        for (source, expected) in [
            ("+SDio 1\n", Some(1)),
            ("+SDio 10\n", Some(10)),
            ("+SDio 1024\n", Some(1024)),
            ("+SDio4\n", Some(4)),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.dirty_io_schedulers, expected, "source: {source:?}");
            assert!(unknown.is_empty(), "source: {source:?}");
        }
    }

    #[test]
    fn plus_sdio_rejects_out_of_range_or_malformed() {
        for source in ["+SDio 0\n", "+SDio 1025\n", "+SDio nope\n", "+SDio\n"] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.dirty_io_schedulers, None, "source: {source:?}");
            assert_eq!(unknown, vec!["+SDio"], "source: {source:?}");
        }
    }

    #[test]
    fn plus_sp_sets_scheduler_percentages() {
        for (source, expected) in [
            ("+SP 50:25\n", Some((50, 25))),
            ("+SP :25\n", Some((100, 25))),
            ("+SP 50:\n", Some((50, 50))),
            ("+SP 150:\n", Some((150, 100))),
            ("+SP 50\n", Some((50, 50))),
            ("+SP50:25\n", Some((50, 25))),
            ("+SP 0\n", Some((0, 0))),
            ("+SP :0\n", Some((100, 0))),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(source));
            assert_eq!(flags.scheduler_percentages, expected, "source: {source:?}");
            assert!(unknown.is_empty(), "source: {source:?}");
        }
    }

    #[test]
    fn plus_sdcpu_and_sdpcpu_parse() {
        let (flags, unknown) = parse_vm_flags(&parse("+SDcpu 4:2\n"));
        assert_eq!(flags.dirty_cpu_schedulers, Some(4));
        assert_eq!(flags.dirty_cpu_schedulers_online, Some(2));
        assert!(unknown.is_empty());

        let (flags, unknown) = parse_vm_flags(&parse("+SDPcpu 50:25\n"));
        assert_eq!(flags.dirty_cpu_percentages, Some((50, 25)));
        assert!(unknown.is_empty());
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
    fn plus_w_reads_only_the_first_character_of_its_operand() {
        for (input, expected) in [
            ("+W warning\n", WarningMap::Warning),
            ("+Werror\n", WarningMap::Error),
            ("+W info\n", WarningMap::Info),
        ] {
            let (flags, unknown) = parse_vm_flags(&parse(input));
            assert_eq!(flags.warning_map, Some(expected), "input {input:?}");
            assert!(unknown.is_empty(), "input {input:?}");
        }
        for input in ["+Wx\n", "+W x\n"] {
            let (flags, unknown) = parse_vm_flags(&parse(input));
            assert_eq!(flags.warning_map, None, "input {input:?}");
            assert!(!unknown.is_empty(), "input {input:?}");
        }
        assert_eq!(vm_flag_support("+Werror"), Some(FlagSupport::Supported));
        assert_eq!(vm_flag_support("+Wx"), Some(FlagSupport::Unsupported));
    }

    /// OTP ends in its usage message for an operand it does not know, glued or
    /// separate; node startup refuses the flag instead of dropping it unknown.
    #[test]
    fn startup_rejects_an_unknown_operand_of_a_known_flag() {
        for (input, flag) in [
            ("+W x\n", "+W"),
            ("+Wx\n", "+W"),
            ("+W\n", "+W"),
            ("+pc bogus\n", "+pc"),
            ("+pcbogus\n", "+pc"),
            ("+C bogus\n", "+C"),
            ("+Cbogus\n", "+C"),
            ("+JPcover maybe\n", "+JPcover"),
            ("+JPcovermaybe\n", "+JPcover"),
        ] {
            let result = parse_vm_flags_checked(&parse(input));
            assert!(
                matches!(&result, Err(ConfigError::BadVmFlag { flag: f, .. }) if *f == flag),
                "input {input:?}: {result:?}"
            );
        }
        for input in ["+W w\n", "+Werror\n", "+pc unicode\n", "+C no_time_warp\n"] {
            assert!(
                parse_vm_flags_checked(&parse(input)).is_ok(),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn epmd_module_comes_from_the_first_occurrence_only() {
        let first_empty = parse("-epmd_module\n-epmd_module later_mod\n");
        assert!(matches!(resolve_epmd_module(&first_empty, None), Ok(None)));
        let first_set = parse("-epmd_module first_mod\n-epmd_module later_mod\n");
        assert!(matches!(
            resolve_epmd_module(&first_set, None),
            Ok(Some(module)) if module == "first_mod"
        ));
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
        use super::SchedulerBindType;
        let args = parse("+stbt s\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Spread));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_stbt_unbound_sets_bind_type() {
        use super::SchedulerBindType;
        let args = parse("+stbt u\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Unbound));
        assert!(unknown.is_empty());
    }

    #[test]
    fn plus_sbt_processor_spread_sets_bind_type() {
        use super::SchedulerBindType;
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
        use super::SchedulerBindType;
        let args = parse("+sbtu\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Unbound));
        assert!(unknown.is_empty());
    }

    #[test]
    fn glued_plus_stbt_unbound_sets_bind_type() {
        use super::SchedulerBindType;
        let args = parse("+stbtu\n");
        let (flags, unknown) = parse_vm_flags(&args);
        assert_eq!(flags.scheduler_bind_type, Some(SchedulerBindType::Unbound));
        assert!(unknown.is_empty());
    }

    #[test]
    fn only_plus_sbt_is_strict_and_neither_accepts_an_unknown_type() {
        for (source, strict) in [("+sbt u\n", true), ("+stbt u\n", false)] {
            let (flags, _) = parse_vm_flags_checked(&parse(source)).expect(source);
            assert_eq!(flags.scheduler_bind_strict, strict, "{source:?}");
        }
        for source in ["+sbtx\n", "+sbt x\n", "+stbt x\n", "+stbt\n"] {
            assert!(
                parse_vm_flags_checked(&parse(source)).is_err(),
                "{source:?}"
            );
        }
    }

    #[test]
    fn plus_stbt_all_variants_parse() {
        use super::SchedulerBindType;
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
    fn debugger_mode_is_disabled_by_default_and_enabled_by_exact_plus_d() {
        let (default, unknown) = parse_vm_flags(&parse(""));
        assert!(!default.debugger_enabled);
        assert!(unknown.is_empty());

        let (enabled, unknown) = parse_vm_flags(&parse("+D\n"));
        assert!(enabled.debugger_enabled);
        assert!(unknown.is_empty());
    }

    #[test]
    fn debugger_line_breakpoints_flag_parsing() {
        let (default, unknown) = parse_vm_flags(&parse(""));
        assert_eq!(default.debugger_line_breakpoints, None);
        assert!(unknown.is_empty());

        let (enabled, unknown) = parse_vm_flags(&parse("+Dibpl true\n"));
        assert_eq!(enabled.debugger_line_breakpoints, Some(true));
        assert!(unknown.is_empty());

        let (disabled, unknown) = parse_vm_flags(&parse("+Dibpl false\n"));
        assert_eq!(disabled.debugger_line_breakpoints, Some(false));
        assert!(unknown.is_empty());

        // OTP takes the value only as a separate argument, and exits otherwise.
        for refused in ["+Dibplfalse", "+Dibplfalse true", "+Dibpl bogus", "+Dibpl"] {
            assert_eq!(
                vm_flag_support(refused.split(' ').next().unwrap()),
                Some(FlagSupport::Supported)
            );
            assert!(
                parse_vm_flags_checked(&parse(refused)).is_err(),
                "{refused}"
            );
        }

        let (invalid, unknown) = parse_vm_flags(&parse("+Dibpl maybe\n"));
        assert_eq!(invalid.debugger_line_breakpoints, None);
        assert!(unknown.contains(&"+Dibpl".to_string()));
    }

    #[test]
    fn coverage_mode_flag_parsing() {
        let (default, unknown) = parse_vm_flags(&parse(""));
        assert_eq!(default.coverage_mode, None);
        assert!(unknown.is_empty());

        let (enabled, unknown) = parse_vm_flags(&parse("+JPcover true\n"));
        assert_eq!(enabled.coverage_mode, Some(VmCoverageMode::LineCounters));
        assert!(unknown.is_empty());

        let (disabled, unknown) = parse_vm_flags(&parse("+JPcover false\n"));
        assert_eq!(disabled.coverage_mode, Some(VmCoverageMode::None));
        assert!(unknown.is_empty());

        let (func, unknown) = parse_vm_flags(&parse("+JPcover function\n"));
        assert_eq!(func.coverage_mode, Some(VmCoverageMode::Function));
        assert!(unknown.is_empty());

        let (func_counters, unknown) = parse_vm_flags(&parse("+JPcover function_counters\n"));
        assert_eq!(
            func_counters.coverage_mode,
            Some(VmCoverageMode::FunctionCounters)
        );
        assert!(unknown.is_empty());

        let (line, unknown) = parse_vm_flags(&parse("+JPcover line\n"));
        assert_eq!(line.coverage_mode, Some(VmCoverageMode::Line));
        assert!(unknown.is_empty());

        let (line_counters, unknown) = parse_vm_flags(&parse("+JPcover line_counters\n"));
        assert_eq!(
            line_counters.coverage_mode,
            Some(VmCoverageMode::LineCounters)
        );
        assert!(unknown.is_empty());

        let (glued, unknown) = parse_vm_flags(&parse("+JPcoverline\n"));
        assert_eq!(glued.coverage_mode, Some(VmCoverageMode::Line));
        assert!(unknown.is_empty());

        let (glued_true, unknown) = parse_vm_flags(&parse("+JPcovertrue\n"));
        assert_eq!(glued_true.coverage_mode, Some(VmCoverageMode::LineCounters));
        assert!(unknown.is_empty());

        let (invalid, unknown) = parse_vm_flags(&parse("+JPcover maybe\n"));
        assert_eq!(invalid.coverage_mode, None);
        assert!(unknown.contains(&"+JPcover".to_string()));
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
        use crate::config::FilenameWarningMode::{Error, Ignore, Warning};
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
        // and `erts_usage()`-aborts (verified vs the pinned OTP: `erl +fnuz` ->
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
        // (verified vs the pinned OTP: `erl +fnl`, `+fnlw`, `+fnlx` all report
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
        // (a hard error under DREAMVM_STRICT_VM_FLAGS), consistent with +pc / +W.
        for input in ["+C bogus\n", "+C\n"] {
            let args = parse(input);
            let (flags, unknown) = parse_vm_flags(&args);
            assert_eq!(flags.time_warp_mode, None, "input {input:?}");
            assert!(unknown.contains(&"+C".to_string()), "input {input:?}");
        }
    }

    // -- -mode interactive|embedded (#104) ------------------------------------

    #[test]
    fn mode_interactive_projects_to_launch_overrides() {
        let args = parse("-name n@h\n-mode interactive\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.boot_mode, Some(BootMode::Interactive));
    }

    #[test]
    fn mode_embedded_projects_to_launch_overrides() {
        let args = parse("-mode embedded\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.boot_mode, Some(BootMode::Embedded));
    }

    #[test]
    fn mode_absent_leaves_boot_mode_none() {
        let args = parse("-name n@h\n-setcookie c\n");
        let cli = project_launch_stream(&args);
        assert_eq!(cli.boot_mode, None);
    }

    #[test]
    fn mode_unknown_value_is_left_for_validation() {
        let args = parse("-mode blastoff\n");
        let cli = project_launch_stream(&args);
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
    fn minimal_projects_to_launch_overrides() {
        let args = parse("-mode minimal\n");
        let cli = project_launch_stream(&args);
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
            Err(super::ConfigError::BadBootMode(v)) => assert_eq!(v, "blastoff"),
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
        assert_eq!(resolve_epmd_module(&args, None).expect("no conflict"), None);
    }

    #[test]
    fn epmd_module_init_arg_form_resolves() {
        let args = parse("-epmd_module my_custom_epmd\n");
        assert_eq!(
            resolve_epmd_module(&args, None).expect("no conflict"),
            Some("my_custom_epmd".to_string())
        );
    }

    #[test]
    fn epmd_module_kernel_app_env_form_resolves() {
        // `-kernel Par Val` pair form: `-kernel epmd_module my_kernel_epmd`.
        let args = parse("-kernel epmd_module my_kernel_epmd\n");
        assert_eq!(
            resolve_epmd_module(
                &args,
                Some(&erly_etf::Term::Atom(
                    erly_symbols::Atom::from_utf8(b"my_kernel_epmd").unwrap()
                ))
            )
            .expect("no conflict"),
            Some("my_kernel_epmd".to_string())
        );
    }

    #[test]
    fn epmd_module_kernel_pair_amongst_other_kernel_pairs_resolves() {
        // A realistic vm.args `-kernel` line carrying several Par/Val pairs; the
        // resolver must pick the epmd_module pair out of the sequence.
        let args = parse("-kernel inet_dist_listen_min 9100 epmd_module my_epmd\n");
        assert_eq!(
            resolve_epmd_module(
                &args,
                Some(&erly_etf::Term::Atom(
                    erly_symbols::Atom::from_utf8(b"my_epmd").unwrap()
                ))
            )
            .expect("no conflict"),
            Some("my_epmd".to_string())
        );
    }

    #[test]
    fn epmd_module_both_sources_is_conflict_error() {
        // OTP errors when both `-epmd_module` and `-kernel epmd_module` are set;
        // the DREAM message is byte-identical for a differential match.
        let args = parse("-epmd_module foo\n-kernel epmd_module bar\n");
        match resolve_epmd_module(
            &args,
            Some(&erly_etf::Term::Atom(
                erly_symbols::Atom::from_utf8(b"bar").unwrap(),
            )),
        ) {
            Err(super::ConfigError::EpmdModuleConflict) => {}
            other => panic!("expected EpmdModuleConflict, got {other:?}"),
        }
    }

    #[test]
    fn epmd_module_conflict_message_matches_otp() {
        let args = parse("-epmd_module foo\n-kernel epmd_module bar\n");
        let err = resolve_epmd_module(
            &args,
            Some(&erly_etf::Term::Atom(
                erly_symbols::Atom::from_utf8(b"bar").unwrap(),
            )),
        )
        .expect_err("conflict");
        assert_eq!(
            err.to_string(),
            "invalid_configuration: either -epmd_module or kernel epmd_module \
             should be specified, not both"
        );
    }
}
