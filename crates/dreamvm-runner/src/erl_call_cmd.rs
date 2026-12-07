//! `erl_call`: run code on a running node over Erlang distribution.
//!
//! OTP ships `erl_call` as a C program built on `erl_interface`. It joins the
//! cluster as a *hidden* node -- conventionally `c17@thishost` -- issues one
//! `rpc:call` to the target node, prints the reply term, and exits. Scripts use
//! it as the shell's way into a live BEAM: `erl_call -sname mynode -a 'erlang
//! node []'`. DREAM reproduces the **command-line surface and behaviour**, not
//! the C implementation: the connection is a real dist handshake driven by
//! `erly_dist::tokio`, and the request is a real `rex` `rpc:call`.
//!
//! Everything a script can observe is part of the contract, so all three
//! channels are reproduced from `lib/erl_interface/src/prog/erl_call.c`:
//!
//! * **stdout** is the reply term rendered by `ei_print_term`, with no trailing
//!   newline. That renderer is not `io:format("~p")`: floats always carry six
//!   fractional digits, binaries print as `#Bin<...>`, pids as `<node.num.ser>`.
//!   `erly_etf`'s `ei_print` module is the port; nothing here reformats its
//!   output.
//! * **stderr** carries the usage text, the `erl_call: ...` diagnostics, and the
//!   `-v` / `-d` flag dump, byte for byte -- including OTP's own `manchine` and
//!   `combinated` typos, which are part of the text a test compares. Like OTP's,
//!   the `-v` / `-d` output echoes the `-c` cookie in plain text.
//! * **exit status** is load-bearing. `0` for success, for `-?`, for a
//!   conflicting flag combination, and for `-q` against a node that is already
//!   gone; `1` for a usage error or a failed connect; `255` for a `-a` argument
//!   that will not parse or whose call never reached the peer (OTP calls
//!   `exit(-1)`); and death by `SIGALRM` when `-timeout` expires. `alarm(2)`
//!   exists only on Unix, so elsewhere `-timeout` is refused with exit `1`.
//!
//! ## The flags this entry refuses
//!
//! An accepted-and-ignored flag is worse than a missing one: the script keeps
//! running and silently does the wrong thing. Two of `erl_call`'s switches are
//! refused with a diagnostic and exit `1` rather than swallowed.
//!
//! * `-R` asks for a *dynamic* node name (the distribution handshake's
//!   name-me negotiation) instead of naming the client node. DREAM's dist
//!   stack implements dynamic names on the acceptor side only; an initiator
//!   cannot currently request one, so the flag cannot be
//!   honoured. `-h` and `-r` both name the client node explicitly and work.
//! * `-__uh_test__` is OTP's private hook for forcing the localhost fallback in
//!   its own test suite. It is not documented surface and has no meaning here.
//!
//! ## Deliberate, flagged divergences
//!
//! * **Canonical host names.** OTP names the client node, and the peer host of
//!   a `NAME@HOST` target, after `ei_gethostbyname(host)->h_name`, the
//!   resolver's canonical name, shortened at the first `.` unless `-name` was
//!   given. Rust's standard resolver returns addresses, not canonical names,
//!   so the canonical name comes from `getent ahostsv4` (the same NSS
//!   `AF_INET` lookup) and the host as given stands in where `getent` is
//!   unavailable or reports none, as on non-Unix targets.
//! * **`-s` when the local address will not resolve.** OTP resolves the local
//!   host *inside the forked child*, so the parent cannot see the failure and
//!   reports `error = -51` after waiting the full ten seconds. This entry
//!   resolves before spawning and reports `error = -99` immediately.
//! * **Standard input is capped.** OTP's `read_stdin` grows its buffer without
//!   limit. This entry stops at 256 MiB and exits `1` with a diagnostic.
//!
//! The default cookie is read as `ei` reads it: `$HOME/.erlang.cookie` only
//! (no XDG search), no file-mode check, and only the first line. An unreadable
//! default cookie (missing, unreadable, over-long, or not UTF-8) ends the run with `can't create C node ...; <cause>` and
//! exit `1`, as OTP's failed `ei_connect_xinit` does; the cause never repeats
//! cookie bytes.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, ToSocketAddrs};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use erly_dist::AsyncAdapter;
use erly_dist::rpc::{GenServerTarget, LocalCaller, Rpc, Status};
use erly_dist::tokio::{
    AliveResolution, ConnectOptions, DFlag, DFlags, DistConnection, HandshakeIdentity,
    HandshakeRole,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

/// `erl_call.c`'s `ERL_S_TIMEOUT`: `erl_start_sys` waited out its window.
const ERL_S_TIMEOUT: i32 = -51;
/// `erl_call.c`'s `ERL_SYS_ERROR`: a system call failed.
const ERL_SYS_ERROR: i32 = -99;

/// `erl_call.c`'s `ERL_START_TIME`, in seconds: how long the parent waits for a
/// node started by `-s` to report back. The C code hardcodes 10 here, ignoring
/// its own `ERL_START_TIME` constant (`erl_call.c:1785`).
const START_WAIT: Duration = Duration::from_secs(10);

/// The exit status OTP produces with `exit(-1)`, which the shell reports as
/// `255`. Used for a `-a` argument that will not parse and for an `-a` call
/// that never reached the peer.
const EXIT_MINUS_ONE: u8 = 255;

/// How long each inbound poll waits before the reply loop re-checks state.
/// `erl_call` blocks indefinitely (only `-timeout`'s `SIGALRM` interrupts it),
/// so this is a loop granularity, not a deadline.
const POLL_SLICE: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------

/// The parsed command line, mirroring `erl_call.c`'s `struct call_flags`.
#[derive(Default)]
struct Flags {
    /// `-s`: start a node if the target is not already running.
    startp: bool,
    /// `-m`: read an Erlang module from stdin, write it to the peer, compile it.
    modp: bool,
    /// `-e`: evaluate stdin as Erlang expressions.
    evalp: bool,
    /// `-r`: derive the client node name from the clock instead of using `c17`.
    randomp: bool,
    /// `-name` (or `-n`) rather than `-sname`. Controls whether host names keep
    /// everything after the first `.`.
    use_long_name: bool,
    /// `-d`.
    debugp: bool,
    /// `-v`.
    verbosep: bool,
    /// `-q`: halt the peer. Overrides `-s`.
    haltp: bool,
    /// `-fetch_stdout`.
    fetch_stdout: bool,
    /// The inverse of `-no_result_term`. Defaults to printing.
    print_result_term: bool,
    /// The port from `-address`, or `None` when `-address` was not given.
    port: Option<u16>,
    /// The host part of `-address`, when it carried one.
    hostname: Option<String>,
    /// `-c COOKIE`, or `None` when `-c` was not given and `ei` falls back to
    /// `$HOME/.erlang.cookie`. An empty `-c ''` is still `Some`.
    cookie: Option<String>,
    /// `-sname` / `-name` / `-n` target.
    node: Option<String>,
    /// `-h NAME`: the client node's own alive name.
    hidden: Option<String>,
    /// `-a 'Mod Fun Args'`.
    apply: Option<Vec<u8>>,
    /// `-x SCRIPT`: the program `-s` runs instead of `erl`.
    script: Option<String>,
}

/// How the argument scan ended.
enum Parsed {
    /// Carry on with these flags.
    Go(Box<Flags>),
    /// Stop with this status. The diagnostic has already been printed.
    Stop(ExitCode),
}

/// Run the `erl_call` compatibility entry.
///
/// `progname` is `argv[0]` verbatim: OTP interpolates it into every usage line,
/// so a caller that invoked the tool by an absolute path sees that path back.
pub(super) fn run(progname: &str, args: &[OsString]) -> ExitCode {
    let flags = match parse(progname, args) {
        Parsed::Go(flags) => *flags,
        Parsed::Stop(code) => return code,
    };

    // `-m` reads stdin before any node is required, so `erl_call -m` with no
    // target blocks on stdin and only then prints its usage (erl_call.c:403).
    let mut module: Option<Vec<u8>> = None;
    let mut modname: Option<String> = None;
    if flags.modp {
        let bytes = match read_stdin() {
            Ok(bytes) => bytes,
            Err(code) => return code,
        };
        modname = module_name_of(&bytes);
        module = Some(bytes);
    }

    if flags.verbosep || flags.debugp {
        eprint!(
            "erl_call: node = {}\nCookie = {}\nflags = {} {} {}\nmodule: name = {} , size = {}\napply = {}\n",
            flags.node.as_deref().unwrap_or(""),
            flags.cookie.as_deref().unwrap_or(""),
            if flags.startp { "startp" } else { "" },
            if flags.verbosep { "verbosep" } else { "" },
            if flags.debugp { "debugp" } else { "" },
            modname.as_deref().unwrap_or(""),
            module.as_ref().map_or(0, Vec::len),
            flags
                .apply
                .as_deref()
                .map_or_else(Default::default, String::from_utf8_lossy),
        );
    }

    // A target is the one thing `erl_call` always needs. Note the status:
    // `usage()` exits 0, so a bare `erl_call` succeeds (erl_call.c:425).
    if flags.node.is_none() && flags.port.is_none() {
        eprint!("{}", usage_text(progname));
        return ExitCode::SUCCESS;
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("erl_call: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = runtime.block_on(execute(&flags, module, modname.as_deref()));
    ExitCode::from(code)
}

/// Scan the command line exactly as `erl_call.c:221-389` does.
///
/// Arguments are native strings. Switch names and plain values are read as
/// text, but the `-a` operand keeps its bytes: its module and function names
/// are Latin-1 atoms, so a byte such as `0xE9` must reach the encoder as
/// itself, not as a replacement character.
fn parse(progname: &str, args: &[OsString]) -> Parsed {
    let mut flags = Flags {
        print_result_term: true,
        ..Flags::default()
    };
    let mut index = 0;
    while index < args.len() {
        let arg_text = args[index].to_string_lossy();
        let arg = arg_text.as_ref();
        let operand = args.get(index + 1);
        let value_text = || operand.map(|value| value.to_string_lossy().into_owned());
        if !arg.starts_with('-') {
            return Parsed::Stop(usage_error(progname, arg));
        }
        match arg {
            "-sname" | "-name" => {
                let Some(value) = value_text() else {
                    return Parsed::Stop(usage_arg(progname, &format!("{arg} ")));
                };
                flags.node = Some(value);
                flags.use_long_name = arg == "-name";
                index += 1;
            }
            "-address" => {
                let Some(value) = value_text() else {
                    return Parsed::Stop(usage_arg(progname, "-address "));
                };
                // `[HOST:]PORT`. OTP splits on the FIRST colon and reads the
                // port with `strtol`, so junk parses as 0 and is rejected by
                // the range check below.
                let (host, port_text) = match value.split_once(':') {
                    Some((host, port)) => (
                        if host.is_empty() {
                            None
                        } else {
                            Some(host.to_owned())
                        },
                        port,
                    ),
                    None => (None, value.as_str()),
                };
                let port = strtol(port_text);
                if !(1..=65535).contains(&port) {
                    return Parsed::Stop(usage_error(progname, "-address"));
                }
                // erl_call.c:250-266 replaces the host only when this
                // `-address` names one; `-address PORT` keeps an earlier host.
                if host.is_some() {
                    flags.hostname = host;
                }
                flags.port = Some(port as u16);
                index += 1;
            }
            "-timeout" => {
                let Some(value) = value_text() else {
                    return Parsed::Stop(usage_arg(progname, "-timeout "));
                };
                let seconds = strtol(&value);
                if seconds <= 0 || seconds >= (1 << 20) {
                    return Parsed::Stop(usage_error(progname, "-timeout"));
                }
                // OTP arms the alarm here, mid-scan, so it is running even if a
                // later argument turns out to be invalid.
                start_timeout(seconds as u32);
                index += 1;
            }
            "-fetch_stdout" => flags.fetch_stdout = true,
            "-no_result_term" => flags.print_result_term = false,
            // Refused rather than accepted-and-ignored; see the module docs.
            "-R" => {
                eprintln!(
                    "erl_call: -R (dynamic node name) is not supported; \
                     name the client node with -h NAME or -r instead"
                );
                return Parsed::Stop(ExitCode::FAILURE);
            }
            "-__uh_test__" => {
                eprintln!(
                    "erl_call: -__uh_test__ is an OTP-internal test hook and is not supported"
                );
                return Parsed::Stop(ExitCode::FAILURE);
            }
            _ => {
                // Everything left must be a two-character switch. OTP checks
                // the length before the switch, so `-sn` and `-verbose` are
                // both illegal arguments rather than near-misses.
                if arg.len() != 2 {
                    return Parsed::Stop(usage_error(progname, arg));
                }
                let letter = arg.as_bytes()[1];
                match letter {
                    b's' => flags.startp = true,
                    b'q' => flags.haltp = true,
                    b'v' => flags.verbosep = true,
                    b'd' => flags.debugp = true,
                    b'r' => flags.randomp = true,
                    b'e' => flags.evalp = true,
                    b'm' => flags.modp = true,
                    b'c' | b'n' | b'h' | b'x' | b'a' => {
                        let Some(value) = operand else {
                            return Parsed::Stop(usage_arg(progname, &format!("{arg} ")));
                        };
                        let text = value.to_string_lossy().into_owned();
                        match letter {
                            b'c' => flags.cookie = Some(text),
                            b'n' => {
                                flags.node = Some(text);
                                flags.use_long_name = true;
                            }
                            b'h' => flags.hidden = Some(text),
                            b'x' => flags.script = Some(text),
                            _ => flags.apply = Some(native_bytes(value)),
                        }
                        index += 1;
                    }
                    b'?' => {
                        eprint!("{}", usage_text(progname));
                        return Parsed::Stop(ExitCode::SUCCESS);
                    }
                    _ => return Parsed::Stop(usage_error(progname, arg)),
                }
            }
        }
        index += 1;
    }

    // Mutually exclusive combinations. All three route through `usage()`, which
    // exits 0 -- a conflicting command line is a SUCCESS status (erl_call.c:394).
    if (flags.modp && flags.evalp)
        || (flags.port.is_some() && flags.startp)
        || (flags.port.is_some() && flags.node.is_some())
    {
        eprint!("{}", usage_text(progname));
        return Parsed::Stop(ExitCode::SUCCESS);
    }

    Parsed::Go(Box::new(flags))
}

/// C `strtol(s, NULL, 10)`: leading space, an optional sign, then as many
/// digits as parse. No digits means 0, and trailing junk is ignored. Overflow
/// saturates at `i64::MAX` before the sign is applied, so the result stays in
/// `-i64::MAX..=i64::MAX`; the `-address` and `-timeout` range checks reject
/// either end.
fn strtol(text: &str) -> i64 {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    let negative = match bytes.get(at) {
        Some(b'-') => {
            at += 1;
            true
        }
        Some(b'+') => {
            at += 1;
            false
        }
        _ => false,
    };
    let mut value: i64 = 0;
    while at < bytes.len() && bytes[at].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[at] - b'0'));
        at += 1;
    }
    if negative { -value } else { value }
}

/// `-timeout Secs`: OTP calls `alarm(2)` and lets `SIGALRM`'s default
/// disposition terminate the process, which the shell reports as signal death
/// rather than an exit status. Reproducing the status means reproducing the
/// mechanism, so this arms the same signal rather than racing a timer thread.
#[cfg(unix)]
fn start_timeout(seconds: u32) {
    nix::unistd::alarm::set(seconds);
}

/// Off Unix there is no `alarm(2)`. Refusing is the honest answer: a `-timeout`
/// that silently never fires would let a wedged call hang a script forever.
#[cfg(not(unix))]
fn start_timeout(_seconds: u32) {
    eprintln!("erl_call: -timeout requires alarm(2) and is only supported on Unix");
    std::process::exit(1);
}

// ---------------------------------------------------------------------------
// Usage and diagnostics
// ---------------------------------------------------------------------------

/// `usage_noexit` (`erl_call.c:1021`), verbatim.
///
/// The two misspellings (`manchine`, `combinated`) are OTP's and are reproduced
/// deliberately: this text is compared byte for byte against the pinned tool.
fn usage_text(progname: &str) -> String {
    format!(
        "\nUsage: {progname} [-[demqrsv]] [-c Cookie] [-h HiddenName] \n\
         \x20           [-x ErlScript] [-a [Mod [Fun [Args]]]] [-timeout Secs]\n\
         \x20           (-n Node | -sname Node | -name Node | -address [HOSTNAME:]PORT)\n\n\
         \x20 where: -a  apply(Mod,Fun,Args) (e.g -a 'erlang length [[a,b,c]]'\n\
         \x20        -c  cookie string; by default read from ~/.erlang.cookie\n\
         \x20        -d  direct Erlang output to ~/.erl_call.out.<Nodename>\n\
         \x20        -e  evaluate contents of standard input (e.g., echo \"X=1,Y=2,{{X,Y}}.\"|{progname} -e ...)\n\
         \x20        -fetch_stdout\n\
         \x20          execute the code, specified with the -a or -e option, in a new\n\
         \x20          process that has a group leader that forwards all stdout (standard\n\
         \x20          output) data so that it is printed to stdout of the\n\
         \x20          {progname} process. See the {progname} man page for additional information.\n\
         \x20        -h  specify a name for the erl_call client node\n\
         \x20        -m  read and compile Erlang module from stdin\n\
         \x20        -n  name of Erlang node, same as -name\n\
         \x20        -name  name of Erlang node, expanded to a fully qualified\n\
         \x20        -sname name of Erlang node, short form will be used\n\
         \x20        -address [HOSTNAME:]PORT of Erlang node\n\
         \x20                 (the default hostname is the hostname of the local manchine)\n\
         \x20                 (e.g., {progname} -address my_host:36303 ...)\n\
         \x20                 (cannot be combinated with -s, -n, -name and -sname)\n\
         \x20        -no_result_term  do not print the result term\n\
         \x20        -timeout  command timeout, in seconds\n\
         \x20        -q  halt the Erlang node (overrides the -s switch)\n\
         \x20        -r  use a random name for the erl_call client node\n\
         \x20        -s  start a new Erlang node if necessary\n\
         \x20        -v  verbose mode, i.e print some information on stderr\n\
         \x20        -x  use specified erl start script, default is erl\n"
    )
}

/// `usage_error` (`erl_call.c:1066`): an argument the scanner cannot use.
fn usage_error(progname: &str, switchname: &str) -> ExitCode {
    eprintln!("Illegal argument '{switchname}'.");
    eprint!("{}", usage_text(progname));
    ExitCode::FAILURE
}

/// `usage_arg` (`erl_call.c:1060`): a switch whose value is missing.
fn usage_arg(progname: &str, switchname: &str) -> ExitCode {
    eprintln!("Missing argument(s) for '{switchname}'.");
    eprint!("{}", usage_text(progname));
    ExitCode::FAILURE
}

// ---------------------------------------------------------------------------
// stdin
// ---------------------------------------------------------------------------

/// The most standard input `erl_call` will hold. OTP's `read_stdin` grows its
/// buffer without limit; a piped payload this large cannot be a module source
/// or an `-e` expression a distribution message could carry.
const MAX_STDIN_BYTES: u64 = 256 * 1024 * 1024;

/// `read_stdin` (`erl_call.c:933`): everything up to EOF, within
/// [`MAX_STDIN_BYTES`].
fn read_stdin() -> Result<Vec<u8>, ExitCode> {
    read_bounded(std::io::stdin().lock(), MAX_STDIN_BYTES)
}

fn read_bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>, ExitCode> {
    let mut buffer = Vec::new();
    // One byte past the limit tells "exactly the limit" from "more than it".
    match reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut buffer)
    {
        Ok(_) if buffer.len() as u64 > limit => {
            eprintln!("erl_call: standard input is larger than {limit} bytes");
            Err(ExitCode::FAILURE)
        }
        Ok(_) => Ok(buffer),
        Err(e) => {
            eprint!(
                "erl_call: can't read stdin, errno = {}",
                e.raw_os_error().unwrap_or(0)
            );
            Err(ExitCode::FAILURE)
        }
    }
}

/// `get_module` (`erl_call.c:964`): find `-module(` and take the identifier
/// after it. Absence is not an error -- OTP silently skips the upload.
fn module_name_of(source: &[u8]) -> Option<String> {
    let needle = b"-module(";
    let start = source
        .windows(needle.len())
        .position(|window| window == needle)?
        + needle.len();
    let mut at = start;
    while source.get(at) == Some(&b' ') {
        at += 1;
    }
    let name_start = at;
    while source
        .get(at)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    {
        at += 1;
    }
    // OTP `memcpy`s the bytes it found even when there are none, yielding an
    // empty name; keep that shape rather than treating it as "not found".
    Some(String::from_utf8_lossy(&source[name_start..at]).into_owned())
}

// ---------------------------------------------------------------------------
// Connect and call
// ---------------------------------------------------------------------------

/// Who the call is for, as `erl_call.c:489-521` works it out.
#[derive(Debug, Eq, PartialEq)]
struct PeerTarget {
    /// The peer's alive name; empty for `-address`, which names no node.
    alive: String,
    /// The host part of the peer's node name: the resolver's canonical name,
    /// shortened unless `-name` was used.
    host: String,
    /// The host the connection is made to. `-address` dials the host as given
    /// (`erl_call.c:544`); a node name dials its own host part.
    dial_host: String,
    /// Whether this host's own name would not resolve and the target is this
    /// host, so loopback stands in (`erl_call.c:456, 502`). No other target
    /// falls back.
    loopback: bool,
}

/// This host's name as the node names use it, and whether its own name failed
/// to resolve (OTP's `use_localhost_fallback`).
#[derive(Debug, Eq, PartialEq)]
struct LocalHost {
    name: String,
    fallback: bool,
}

/// Work out the peer from the target flags. `lookup` is `ei_gethostbyname`'s
/// canonical name; `Err` carries the host that did not resolve.
fn peer_target(
    flags: &Flags,
    local: &LocalHost,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<PeerTarget, String> {
    let (alive, given) = match (&flags.port, &flags.node) {
        (Some(_), _) => (
            String::new(),
            flags.hostname.clone().unwrap_or_else(|| local.name.clone()),
        ),
        (None, Some(node)) => match node.split_once('@') {
            Some((alive, host)) => (alive.to_owned(), host.to_owned()),
            None => (node.clone(), local.name.clone()),
        },
        (None, None) => unreachable!("run() rejects a command line with no target"),
    };
    // On this host with an unresolvable own name the lookup is bound to fail,
    // so OTP skips it and lets the connection use loopback (erl_call.c:502).
    if local.fallback && given == local.name {
        return Ok(PeerTarget {
            alive,
            host: local.name.clone(),
            dial_host: local.name.clone(),
            loopback: true,
        });
    }
    let canonical = lookup(&given).ok_or_else(|| given.clone())?;
    let host = shorten_host(&canonical, flags.use_long_name);
    let dial_host = if flags.port.is_some() {
        given
    } else {
        host.clone()
    };
    Ok(PeerTarget {
        alive,
        host,
        dial_host,
        loopback: false,
    })
}

/// Everything after argument parsing. Returns the process exit status.
async fn execute(flags: &Flags, module: Option<Vec<u8>>, modname: Option<&str>) -> u8 {
    // The client node's own name: `c17@thishost` unless `-h` or `-r` says
    // otherwise (erl_call.c:435).
    let alive = match &flags.hidden {
        Some(name) => name.clone(),
        None => {
            let suffix = if flags.randomp {
                seconds_since_epoch() % 997
            } else {
                17
            };
            format!("c{suffix}")
        }
    };

    let Some(local) = local_host(flags.use_long_name, canonical_host) else {
        eprintln!("erl_call: failed to get host name: 0");
        return 1;
    };
    let self_name = format!("{alive}@{}", local.name);

    // `ei_connect_xinit` reads the default cookie before any target is
    // resolved, and a failure there ends the run (erl_call.c:480).
    let cookie = match resolve_cookie(flags, || read_ei_cookie(ei_home().as_deref())) {
        Ok(cookie) => cookie,
        Err(cause) => {
            eprintln!("erl_call: can't create C node {self_name}; {cause}");
            return 1;
        }
    };

    // Work out the peer's name and host. With `-address` the host defaults to
    // this one; otherwise anything after `@` in the target wins (erl_call.c:489).
    // The target host must resolve for both forms (erl_call.c:509).
    let target = match peer_target(flags, &local, canonical_host) {
        Ok(target) => target,
        Err(host) => {
            eprintln!("erl_call: can't ei_gethostbyname({host})");
            return 1;
        }
    };
    let nodename = format!("{}@{}", target.alive, target.host);

    // Connect. `-s` may start the node first, but `-q` overrides `-s`
    // (erl_call.c:528).
    let mut session = if flags.startp && !flags.haltp {
        match connect_or_start(flags, &self_name, &nodename, &target, &cookie).await {
            Ok(session) => session,
            Err(code) => return code,
        }
    } else {
        match dial(flags, &self_name, &nodename, &target, &cookie).await {
            Ok(session) => session,
            Err(()) => {
                // A `-q` against an already-dead node is a success: the node is
                // gone, which is what was asked for (erl_call.c:534).
                if flags.haltp {
                    return 0;
                }
                match flags.port {
                    // OTP prints the host as given, empty when it defaulted to
                    // this one (erl_call.c:550).
                    Some(port) => eprintln!(
                        "erl_call: failed to connect to node with address \"{}:{port}\"",
                        flags.hostname.as_deref().unwrap_or("")
                    ),
                    None => eprintln!("erl_call: failed to connect to node {nodename}"),
                }
                return 1;
            }
        }
    };

    if flags.haltp {
        // OTP ignores the result of the halt call, including a transport
        // failure, and always exits 0 (erl_call.c:573 keeps the FIXME).
        let _ = session.call("erlang", "halt", Term::Nil, false).await;
        return 0;
    }

    if flags.verbosep {
        match flags.port {
            Some(port) => eprintln!(
                "erl_call: we are now connected to node with address \"{}:{port}\"",
                flags.hostname.as_deref().unwrap_or("")
            ),
            None => eprintln!("erl_call: we are now connected to node \"{nodename}\""),
        }
    }

    // `-m`: ship the source, then compile it on the peer.
    if let (Some(source), Some(name)) = (module.as_ref(), modname) {
        let filename = format!("{name}.erl");
        let write_args = list(vec![charlist(&filename), Term::Binary(source.clone())]);
        if session
            .call("file", "write_file", write_args, false)
            .await
            .is_err()
        {
            eprintln!("erl_call: can't write to source file {filename}");
            return 1;
        }
        let Ok(filename_atom) = Atom::from_utf8(filename.as_bytes()) else {
            eprintln!("erl_call: can't compile file {filename}");
            return 1;
        };
        let compile_args = list(vec![Term::Atom(filename_atom), Term::Nil]);
        if session.call("c", "c", compile_args, false).await.is_err() {
            // OTP reports and carries on: the compile failure is not fatal
            // (erl_call.c:666 prints and falls through).
            eprintln!("erl_call: can't compile file {filename}");
        }
    }

    // `-e`: evaluate stdin.
    if flags.evalp {
        let source = match read_stdin() {
            Ok(bytes) => bytes,
            Err(_) => return 1,
        };
        let args = list(vec![Term::Binary(source.clone())]);
        match session
            .call("erl_eval", "eval_str", args, flags.fetch_stdout)
            .await
        {
            Ok(reply) => {
                if let Err(code) = print_result(flags, &reply) {
                    return code;
                }
            }
            Err(_) => {
                eprintln!(
                    "erl_call: evaluating input failed: {}",
                    String::from_utf8_lossy(&source)
                );
                return 1;
            }
        }
    }

    // `-a`: apply a function. Runs after `-e` when both were given.
    if let Some(apply) = &flags.apply {
        let Some((module_text, function_text, args_text)) = split_apply_string(apply) else {
            eprintln!("erl_call: wrong format of apply string (1)");
            return 1;
        };
        if flags.verbosep {
            eprintln!(
                "erl_call: module = {}, function = {}, args = {}",
                String::from_utf8_lossy(&module_text),
                String::from_utf8_lossy(&function_text),
                String::from_utf8_lossy(&args_text),
            );
        }
        // The `-a` argument list is not Erlang source: it is `ei`'s own
        // `ei_x_format_wo_ver` dialect, which rejects binaries, ignores
        // backslash escapes, and stops after one term.
        //
        // One rule lives here rather than in the shared scanner. `ei_format`
        // reads `~` as a format directive that consumes a C vararg, and
        // `erl_call` calls it with none, so *any* tilde, inside a quoted
        // string as much as bare, makes the parse fail. `erly_etf`'s
        // `ei_term` parser models the term grammar, not the directive escape,
        // so the check is applied before handing it the text.
        let parsed = if args_text.contains(&b'~') {
            Err(())
        } else {
            erly_etf::ei::ei_term::parse_term_only(&args_text).map_err(|_| ())
        };
        let Ok(args) = parsed else {
            eprint!(
                "erl_call: Failed to parse arguments,\n\
                 see the documentation for allowed term types.\n\
                 Arguments: {}\n",
                String::from_utf8_lossy(&args_text)
            );
            return EXIT_MINUS_ONE;
        };
        match session
            .call(&module_text, &function_text, args, flags.fetch_stdout)
            .await
        {
            Ok(reply) => {
                if let Err(code) = print_result(flags, &reply) {
                    return code;
                }
            }
            // OTP prints nothing here and exits -1 (erl_call.c:772's FIXME).
            Err(_) => return EXIT_MINUS_ONE,
        }
    }

    0
}

/// Print a reply term unless `-no_result_term` was given. `printf` in OTP
/// ignores a failed write; here the failure is reported and fails the command,
/// since a result that never reached the caller is not a success.
fn print_result(flags: &Flags, reply: &Term) -> Result<(), u8> {
    if !flags.print_result_term {
        return Ok(());
    }
    let text = erly_etf::ei::ei_print::print_term(reply);
    crate::write_stdout_report(text.as_bytes()).map_err(|error| {
        eprintln!("erl_call: cannot write the result to stdout: {error}");
        1
    })
}

/// `split_apply_string` (`erl_call.c:883`): up to three whitespace-separated
/// fields, with defaults for the ones that are missing. Returns `None` for an
/// argument that is empty or all whitespace. Works on bytes, as C does, so a
/// Latin-1 module or function name arrives unaltered; whitespace is C
/// `isspace`.
fn split_apply_string(apply: &[u8]) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    let rest = skip_space(apply);
    if rest.is_empty() {
        return None;
    }
    let (module, rest) = eat_token(rest);
    let rest = skip_space(rest);
    if rest.is_empty() {
        // `-a mod` means `mod:start()`.
        return Some((module, b"start".to_vec(), b"[]".to_vec()));
    }
    let (function, rest) = eat_token(rest);
    let rest = skip_space(rest);
    if rest.is_empty() {
        return Some((module, function, b"[]".to_vec()));
    }
    // Everything left is the argument term, spaces included.
    Some((module, function, rest.to_vec()))
}

/// `SKIP_SPACE` (`erl_call.c:880`).
fn skip_space(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&byte| !crate::is_c_space(byte))
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// `EAT` (`erl_call.c:881`): take bytes up to the next whitespace.
fn eat_token(bytes: &[u8]) -> (Vec<u8>, &[u8]) {
    let end = bytes
        .iter()
        .position(|&byte| crate::is_c_space(byte))
        .unwrap_or(bytes.len());
    (bytes[..end].to_vec(), &bytes[end..])
}

/// A command-line argument's bytes as the OS holds them.
fn native_bytes(arg: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStrExt::as_bytes(arg).to_vec()
    }
    #[cfg(not(unix))]
    {
        arg.to_string_lossy().into_owned().into_bytes()
    }
}

/// Build a proper Erlang list.
fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build an Erlang string (a list of character codes), the shape
/// `ei_encode_string` produces.
fn charlist(text: &str) -> Term {
    list(text.bytes().map(Term::SmallInteger).collect::<Vec<_>>())
}

/// Seconds since the epoch, for `-r`'s `time(NULL) % 997`.
fn seconds_since_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `format_node_hostname` (`erl_call.c:171`): short names stop at the first dot.
fn shorten_host(host: &str, use_long_name: bool) -> String {
    if use_long_name {
        return host.to_owned();
    }
    match host.split_once('.') {
        Some((short, _)) => short.to_owned(),
        None => host.to_owned(),
    }
}

/// The host part of this process's own node name: the canonical name of
/// `gethostname(2)`, shortened unless `-name` was given. When that name does
/// not resolve OTP keeps the raw hostname and falls back to loopback
/// (`erl_call.c:455`).
fn local_host(use_long_name: bool, lookup: impl Fn(&str) -> Option<String>) -> Option<LocalHost> {
    let raw = raw_hostname()?;
    Some(match lookup(&raw) {
        Some(canonical) => LocalHost {
            name: shorten_host(&canonical, use_long_name),
            fallback: false,
        },
        None => LocalHost {
            name: shorten_host(&raw, use_long_name),
            fallback: true,
        },
    })
}

#[cfg(unix)]
fn raw_hostname() -> Option<String> {
    nix::unistd::gethostname().ok()?.into_string().ok()
}

#[cfg(not(unix))]
fn raw_hostname() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// `ei_gethostbyname(host)->h_name`: the resolver's canonical name for a host
/// that resolves, `None` for one that does not.
fn canonical_host(host: &str) -> Option<String> {
    (host, 0u16).to_socket_addrs().ok()?;
    Some(resolver_canonical_name(host).unwrap_or_else(|| host.to_owned()))
}

/// The canonical name the system resolver reports for `host`. An address
/// literal is its own name, as `gethostbyname` treats it.
#[cfg(unix)]
fn resolver_canonical_name(host: &str) -> Option<String> {
    if host.parse::<IpAddr>().is_ok() {
        return None;
    }
    let output = std::process::Command::new("getent")
        .args(["ahostsv4", "--", host])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    canonical_from_ahosts(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(not(unix))]
fn resolver_canonical_name(_host: &str) -> Option<String> {
    None
}

/// The canonical name in `getent ahostsv4` output: the third column of the
/// first line (`ADDRESS STREAM CANONICAL`); later lines leave it blank.
#[cfg(unix)]
fn canonical_from_ahosts(output: &str) -> Option<String> {
    output
        .lines()
        .next()?
        .split_whitespace()
        .nth(2)
        .map(str::to_owned)
}

/// The cookie for the handshake: `-c` when given, else `$HOME/.erlang.cookie`
/// read the way `ei_connect_xinit`'s NULL cookie makes `ei` read it.
///
/// An unreadable default cookie is an error, as OTP's failed `ei_connect_xinit`
/// is. The message names the cause but never echoes cookie bytes.
fn resolve_cookie(
    flags: &Flags,
    read_default: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    match &flags.cookie {
        Some(cookie) => Ok(cookie.clone()),
        None => read_default(),
    }
}

/// `ei`'s `EI_MAX_COOKIE_SIZE`: the longest cookie the C node keeps.
const EI_MAX_COOKIE_SIZE: usize = 512;

/// The directory `get_home` (`ei_connect.c`) names: `HOME` on Unix, and on
/// Windows `HOMEDRIVE` followed by `HOMEPATH`, which must both be set.
fn ei_home() -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    {
        let mut home = std::env::var_os("HOMEDRIVE")?;
        home.push(std::env::var_os("HOMEPATH")?);
        Some(home)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

/// Read `.erlang.cookie` under `home` as `get_cookie` does (`ei_connect.c`):
/// `.` when `home` is unset, no XDG lookup, and no mode check. The cookie is the
/// file's text up to the first CR or LF. A file longer than
/// [`EI_MAX_COOKIE_SIZE`] whose next byte is not whitespace is rejected.
fn read_ei_cookie(home: Option<&std::ffi::OsStr>) -> Result<String, String> {
    use std::io::Read as _;
    let path =
        std::path::Path::new(home.unwrap_or(std::ffi::OsStr::new("."))).join(".erlang.cookie");
    let file = std::fs::File::open(&path).map_err(|error| {
        format!(
            "can't open cookie file {}: {}",
            path.display(),
            error.kind()
        )
    })?;
    let mut bytes = Vec::new();
    file.take(EI_MAX_COOKIE_SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("reading cookie file {}: {}", path.display(), error.kind()))?;
    if bytes.len() > EI_MAX_COOKIE_SIZE {
        if !bytes[EI_MAX_COOKIE_SIZE].is_ascii_whitespace() {
            return Err(format!("cookie in {} is too long", path.display()));
        }
        bytes.truncate(EI_MAX_COOKIE_SIZE);
    }
    let end = bytes
        .iter()
        .position(|&byte| byte == b'\r' || byte == b'\n')
        .unwrap_or(bytes.len());
    bytes.truncate(end);
    // Never echo the bytes: they are the shared secret.
    String::from_utf8(bytes)
        .map_err(|_| format!("the cookie in {} is not valid UTF-8", path.display()))
}

/// One connected client node plus the RPC state machine driving it.
struct Session {
    connection: DistConnection<tokio::net::TcpStream>,
    rpc: Rpc,
}

/// Establish the dist connection. `Err(())` means "not connected"; the caller
/// owns the diagnostic because `-q` turns that into a success.
async fn dial(
    flags: &Flags,
    self_name: &str,
    nodename: &str,
    target: &PeerTarget,
    cookie: &str,
) -> Result<Session, ()> {
    let local = NodeName::parse(self_name).map_err(|_| ())?;
    let creation = ((seconds_since_epoch() % 3) + 1) as u32;
    let identity =
        HandshakeIdentity::new(local, creation, HandshakeRole::Initiator, DFlags::default());
    let epmd_port = std::env::var("ERL_EPMD_PORT")
        .ok()
        .and_then(|raw| raw.parse::<u16>().ok())
        .filter(|&port| port > 0)
        .unwrap_or(4369);
    let epmd_address = target_address(target, epmd_port, resolve_address).ok_or(())?;
    let options = ConnectOptions {
        epmd_address,
        alive_resolution: AliveResolution::Replace,
        ..ConnectOptions::default()
    };

    let connection = match flags.port {
        // `-address` names a distribution port, not a node, so there is no
        // EPMD step and the peer's node name is unknown until it announces
        // itself mid-handshake. OTP's `ei_connect_host_port` simply never
        // checks the name; erly's initiator always does. So the first attempt
        // is a probe under a placeholder name: its handshake fails on the name
        // mismatch, which reports the peer's real name, and a second, separate
        // connection dials with that name. The peer sees both attempts.
        Some(port) => {
            let address = target_address(target, port, resolve_address).ok_or(())?;
            let probe = NodeName::parse(&format!("dream_erl_call_probe@{}", target.dial_host))
                .map_err(|_| ())?;
            match erly_dist::tokio::connect_at(address, &identity, &probe, cookie, &options).await {
                Ok(connection) => connection,
                Err(error) => {
                    let actual = peer_name_from_mismatch(&error).ok_or(())?;
                    let peer = NodeName::parse(&actual).map_err(|_| ())?;
                    erly_dist::tokio::connect_at(address, &identity, &peer, cookie, &options)
                        .await
                        .map_err(|_| ())?
                }
            }
        }
        None => {
            let peer = NodeName::parse(nodename).map_err(|_| ())?;
            erly_dist::tokio::connect(&identity, &peer, cookie, &options)
                .await
                .map_err(|_| ())?
        }
    };

    let creation = connection.local_creation();
    let caller = LocalCaller::try_from_raw(connection.local_node_name().clone(), creation)
        .or_else(|| LocalCaller::try_from_raw(connection.local_node_name().clone(), 1))
        .ok_or(())?;
    let spawn_negotiated = connection.negotiated_flags().contains(DFlag::Spawn);
    Ok(Session {
        connection,
        rpc: Rpc::new(caller, spawn_negotiated),
    })
}

/// The socket address of the target's dial host. Only the local-host fallback
/// target may fall back to loopback; a remote host that fails to resolve is a
/// failed connection, not a connection to this machine.
fn target_address(
    target: &PeerTarget,
    port: u16,
    resolve: impl Fn(&str, u16) -> Option<SocketAddr>,
) -> Option<SocketAddr> {
    resolve(&target.dial_host, port).or_else(|| {
        target
            .loopback
            .then(|| SocketAddr::from(([127, 0, 0, 1], port)))
    })
}

/// The node name a failed handshake reported, when it failed only because the
/// peer is not the node the initiator named. This is how `-address` discovers
/// the name it was never told.
fn peer_name_from_mismatch(error: &erly_dist::tokio::DistTokioError) -> Option<String> {
    use erly_dist::tokio::{CloseReason, DistError, DistTokioError};
    let DistTokioError::ClosedDuringHandshake {
        reason: CloseReason::ProtocolError(inner),
    } = error
    else {
        return None;
    };
    match inner.as_ref() {
        DistError::NameMismatch { got, .. } => Some(got.clone()),
        _ => None,
    }
}

/// Resolve `host:port` to one socket address, preferring IPv4.
///
/// `ei_connect_host_port` resolves through `ei_gethostbyname`, which is
/// `AF_INET`, so `-address` reaches an IPv4 listener. Taking whatever the
/// resolver returns first would hand back a link-local IPv6 address on a
/// dual-stack host and refuse the connection against a node listening on IPv4.
fn resolve_address(host: &str, port: u16) -> Option<SocketAddr> {
    let mut candidates = (host, port).to_socket_addrs().ok()?;
    let first = candidates.next()?;
    if first.is_ipv4() {
        return Some(first);
    }
    Some(candidates.find(SocketAddr::is_ipv4).unwrap_or(first))
}

/// Encode an `erl_call` RPC module or function name using OTP `ei_x_encode_atom`
/// Latin-1 semantics: each byte in `0..=255` maps to its Latin-1 codepoint,
/// capped at 255 bytes (`ei_connect.c`).
fn encode_rpc_atom(name: &[u8]) -> Result<Atom, ()> {
    Atom::from_latin1(name).map_err(|_| ())
}

/// Truncate `rex_stdout` payload bytes at the first NUL byte (`0x00`),
/// matching OTP `erl_call.c`'s `printf("%s", ...)` C-string output semantics.
fn truncate_c_stdout(bytes: &[u8]) -> &[u8] {
    match bytes.iter().position(|&b| b == 0) {
        Some(nul) => &bytes[..nul],
        None => bytes,
    }
}

impl Session {
    /// Issue one `rpc:call` and wait for the reply.
    ///
    /// The request goes to the peer's registered `rex` server as the ordinary
    /// `'$gen_call'` envelope, but the request term is built here rather than
    /// taken from `Rpc::call`, because the group-leader slot has to carry the
    /// value `ei_rpc` puts there:
    ///
    /// * Normally the bare atom **`user`**. `rpc.erl`'s `set_group_leader/1`
    ///   treats that as "resolve `whereis(user)` on *this* node", so remote IO
    ///   goes to the peer's own io server. Sending a pid instead would make the
    ///   caller the group leader, and any call that prints -- `io:format/1`,
    ///   for one -- would block forever waiting for this program to answer an
    ///   io_request it never answers. That is a hang, not a wrong value.
    /// * With `-fetch_stdout`, `{send_stdout_to_caller, SelfPid}`, so the peer
    ///   spawns a group leader that forwards IO back as `{rex_stdout, Binary}`
    ///   messages. Those are printed as they arrive and are not part of the
    ///   reply, exactly as `rpc_print_node_stdout` (`erl_call.c:1137`) does.
    ///
    /// `Err(())` means the call never produced a reply -- a transport failure.
    /// A remote crash is *not* a failure here: OTP's `ei_rpc` returns success
    /// for any well-formed `{rex, Reply}`, so `{badrpc, ...}` is printed as an
    /// ordinary result term and the status stays 0.
    async fn call(
        &mut self,
        module: impl AsRef<[u8]>,
        function: impl AsRef<[u8]>,
        args: Term,
        fetch_stdout: bool,
    ) -> Result<Term, ()> {
        let mut stdout = std::io::stdout();
        self.call_with_stdout(module, function, args, fetch_stdout, &mut stdout)
            .await
    }

    async fn call_with_stdout<W: Write>(
        &mut self,
        module: impl AsRef<[u8]>,
        function: impl AsRef<[u8]>,
        args: Term,
        fetch_stdout: bool,
        stdout: &mut W,
    ) -> Result<Term, ()> {
        let module = encode_rpc_atom(module.as_ref())?;
        let function = encode_rpc_atom(function.as_ref())?;
        let gleader = if fetch_stdout {
            Term::Tuple(vec![
                Term::Atom(Atom::known("send_stdout_to_caller")),
                Term::Pid(self.rpc.self_pid().clone()),
            ])
        } else {
            Term::Atom(Atom::known("user"))
        };
        let request = Term::Tuple(vec![
            Term::Atom(Atom::known("call")),
            Term::Atom(module),
            Term::Atom(function),
            args,
            gleader,
        ]);
        let (pending, request) = self
            .rpc
            .gen_server_call(GenServerTarget::Named(Atom::known("rex")), request);

        self.connection.send(request).await.map_err(|_| ())?;

        loop {
            let events = self
                .connection
                .poll_with_timeout(POLL_SLICE)
                .await
                .map_err(|_| ())?;
            for event in events {
                // `{rex_stdout, Binary}` is an unsolicited message to this
                // node, not a reply, so it must be taken before the state
                // machine sees it (which would discard it).
                if fetch_stdout && let Some(bytes) = rex_stdout_payload(&event) {
                    let _ = stdout.write_all(truncate_c_stdout(bytes));
                    let _ = stdout.flush();
                    continue;
                }
                self.rpc.on_event(event);
            }
            // A close drains every pending call, so `poll` then reports
            // `Unknown`.
            match self.rpc.poll(pending) {
                Status::Ready(term) => return Ok(term),
                Status::Pending => {}
                Status::Unknown => return Err(()),
            }
        }
    }
}

/// The binary from a `{rex_stdout, Binary}` message, if this event is one.
fn rex_stdout_payload(event: &erly_dist::tokio::DistEvent) -> Option<&[u8]> {
    use erly_dist::tokio::{DistEvent, DistMessage};
    let message = match event {
        DistEvent::Message(message) => message.as_ref(),
        _ => return None,
    };
    let payload = match message {
        DistMessage::Send { message, .. } => message,
        // OTP 29 sends `{rex_stdout, _}` as SEND_SENDER (op 22), which names
        // the sender explicitly; SEND (op 2) is the older shape.
        DistMessage::SendSender { message, .. } => message,
        // The target is not constrained: an alias-targeted signal is the RPC
        // reply, whose payload is `{[alias|Mref], Reply}` -- a tuple whose head
        // is a list, so the `rex_stdout` tag check below never matches it.
        DistMessage::AltactSigSend {
            is_exit: false,
            payload,
            ..
        } => payload,
        _ => return None,
    };
    let Term::Tuple(elements) = payload else {
        return None;
    };
    match elements.as_slice() {
        [Term::Atom(tag), Term::Binary(bytes)] if tag.as_str() == "rex_stdout" => Some(bytes),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// -s: start a node that is not running
// ---------------------------------------------------------------------------

/// `do_connect` (`erl_call.c:804`): connect, and if that fails start a node and
/// connect again.
async fn connect_or_start(
    flags: &Flags,
    self_name: &str,
    nodename: &str,
    target: &PeerTarget,
    cookie: &str,
) -> Result<Session, u8> {
    if let Ok(session) = dial(flags, self_name, nodename, target, cookie).await {
        if flags.verbosep {
            eprintln!("erl_call: now connected to node {nodename}");
        }
        return Ok(session);
    }

    if let Err(error) = start_node(flags, &target.alive, cookie) {
        eprintln!("erl_call: unable to start node, error = {error}");
        return Err(1);
    }

    match dial(flags, self_name, nodename, target, cookie).await {
        Ok(session) => {
            if flags.verbosep {
                eprintln!("erl_call: now connected to node \"{nodename}\"");
            }
            Ok(session)
        }
        Err(()) => {
            // `ei_connect` distinguishes five failure causes; without that
            // detail the generic arm is the honest one (erl_call.c:871).
            eprintln!("erl_call: error during connect");
            Err(1)
        }
    }
}

/// `erl_start_sys` (`erl_call.c:1715`): listen on an ephemeral port, start the
/// node with `-s erl_reply reply Host Port Magic`, and wait for it to dial back.
fn start_node(flags: &Flags, alive: &str, cookie: &str) -> Result<(), i32> {
    let Some(local_ip) = local_ipv4() else {
        // OTP discovers this inside the forked child, so its parent reports a
        // timeout instead. See the module docs.
        eprint!("erl_call: failed to find hostname\r\n");
        return Err(ERL_SYS_ERROR);
    };
    let listener =
        TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).map_err(|_| ERL_SYS_ERROR)?;
    let port = listener.local_addr().map_err(|_| ERL_SYS_ERROR)?.port();
    listener.set_nonblocking(true).map_err(|_| ERL_SYS_ERROR)?;

    // OTP uses the forked child's pid purely as a nonce; any unique value does
    // the same job (erl_call.c:1783 calls it "the magic number").
    let magic = std::process::id();
    let program = flags.script.as_deref().unwrap_or("erl");
    let name_flag = if flags.use_long_name {
        "-name"
    } else {
        "-sname"
    };
    let mut command = format!(
        "exec {program} -noinput {name_flag} {alive} -s erl_reply reply {local_ip} {port} {magic} "
    );
    // `do_connect` passes the cookie through as extra `erl` arguments
    // (erl_call.c:827).
    if flags.cookie.is_some() {
        command.push_str(&format!(" -setcookie {cookie}"));
    }

    // OTP echoes the whole command, `-setcookie` included (erl_call.c:1527).
    if flags.verbosep {
        eprintln!("erl_call: sh -c {command}");
    }

    // OTP closes every descriptor below 64 in the forked child before `execvp`
    // (erl_call.c:1527). Null stdio covers only the three standard streams: the
    // started node is kept off this terminal, but any other inherited descriptor
    // stays open here where OTP's child would have closed it.
    let child = std::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| ERL_SYS_ERROR)?;

    wait_for_erlang(&listener, magic, START_WAIT).inspect_err(|_| {
        // `wait_for_erlang` timing out makes OTP kill the child it forked.
        // The startup error still wins; a child that could not be stopped is
        // reported beside it.
        if let Err(error) = kill_child(child) {
            eprintln!("erl_call: cannot stop the node it started: {error}");
        }
    })
}

/// `wait_for_erlang` (`erl_call.c:1589`): accept one connection and check that
/// the node sent the magic number back, all within `wait`.
fn wait_for_erlang(listener: &TcpListener, magic: u32, wait: Duration) -> Result<(), i32> {
    let deadline = Instant::now() + wait;
    let expected = magic.to_string();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ERL_S_TIMEOUT);
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                // The sign-on read spends what is left of the outer wait,
                // sampled after the accept, not a window of its own.
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(ERL_S_TIMEOUT);
                }
                stream
                    .set_read_timeout(Some(remaining.min(Duration::from_secs(1))))
                    .map_err(|_| ERL_SYS_ERROR)?;
                let mut buffer = [0u8; 16];
                match std::io::Read::read(&mut stream, &mut buffer) {
                    Ok(read) => {
                        let seen = String::from_utf8_lossy(&buffer[..read]);
                        if seen.trim() == expected && Instant::now() <= deadline {
                            return Ok(());
                        }
                    }
                    // A silent connection ends with the window; the loop
                    // then reports the timeout once the deadline passes.
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => return Err(ERL_SYS_ERROR),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(remaining.min(Duration::from_millis(50)));
            }
            Err(_) => return Err(ERL_SYS_ERROR),
        }
    }
}

/// How long [`kill_child`] waits for the killed node to be reaped.
const REAP_WAIT: Duration = Duration::from_secs(1);

/// Stop a node that never reported back: `SIGKILL` at once via
/// `Child::kill`, then poll `try_wait` for a bounded time to reap it. OTP's
/// `erl_call` sends `SIGINT` first and escalates to `SIGKILL`, with
/// nonblocking reap checks (`erl_call.c:1786-1795`). The reap is attempted
/// even when the kill fails (`kill` also fails for a child that already
/// exited), and the first error is the one reported.
fn kill_child(mut child: std::process::Child) -> std::io::Result<()> {
    let killed = child.kill();
    let deadline = Instant::now() + REAP_WAIT;
    let reaped = loop {
        match child.try_wait() {
            Ok(Some(_)) => break Ok(()),
            Ok(None) if Instant::now() >= deadline => {
                break Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the node did not exit after SIGKILL",
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(error) => break Err(error),
        }
    };
    killed.and(reaped)
}

/// This host's first IPv4 address, for the address `erl_reply` dials back on.
fn local_ipv4() -> Option<std::net::Ipv4Addr> {
    let host = local_host(true, canonical_host)?.name;
    let found = (host.as_str(), 0u16)
        .to_socket_addrs()
        .ok()?
        .find_map(|address| match address.ip() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        });
    // A lookup that resolves but carries no IPv4 answer (IPv6-only host)
    // still leaves a loopback the started node can reach, and OTP's own
    // localhost fallback lands here. A failed lookup returns `None` and the
    // caller reports startup failure.
    Some(found.unwrap_or(std::net::Ipv4Addr::LOCALHOST))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn strtol_matches_c_semantics() {
        assert_eq!(strtol("42"), 42);
        assert_eq!(strtol("  -7abc"), -7);
        // No leading digits is 0, which is how OTP's range checks reject junk.
        assert_eq!(strtol("abc"), 0);
        assert_eq!(strtol(""), 0);
        assert_eq!(strtol("+65535"), 65535);
    }

    #[test]
    fn apply_string_fills_in_the_missing_fields() {
        let split = |text: &[u8]| {
            split_apply_string(text).map(|(module, function, args)| {
                (
                    String::from_utf8(module).unwrap(),
                    String::from_utf8(function).unwrap(),
                    String::from_utf8(args).unwrap(),
                )
            })
        };
        let fields = |m: &str, f: &str, a: &str| Some((m.to_owned(), f.to_owned(), a.to_owned()));
        assert_eq!(split(b"erlang node []"), fields("erlang", "node", "[]"));
        // Only a module means `Mod:start()`.
        assert_eq!(split(b"  mymod  "), fields("mymod", "start", "[]"));
        assert_eq!(split(b"mymod myfun"), fields("mymod", "myfun", "[]"));
        // The argument term keeps its internal spaces.
        assert_eq!(split(b"lists seq [1, 5]"), fields("lists", "seq", "[1, 5]"));
        assert_eq!(split(b"   "), None);
        // C `isspace` separates fields: vertical tab and form feed included.
        assert_eq!(
            split(b"\x0bmymod\x0cmyfun\x0b[1]"),
            fields("mymod", "myfun", "[1]")
        );
    }

    /// A module or function byte that is not UTF-8 reaches the atom encoder
    /// as itself: `0xE9` is U+00E9 in Latin-1, not the three bytes of a
    /// replacement character.
    #[cfg(unix)]
    #[test]
    fn non_utf8_apply_bytes_survive_parsing_and_latin1_encoding() {
        use std::os::unix::ffi::OsStringExt;
        let apply = OsString::from_vec(b"caf\xe9 f\xe9 []".to_vec());
        let args = vec![
            OsString::from("-sname"),
            OsString::from("n"),
            OsString::from("-a"),
            apply,
        ];
        let Parsed::Go(flags) = parse("erl_call", &args) else {
            panic!("a native -a operand must parse");
        };
        let (module, function, _) =
            split_apply_string(&flags.apply.expect("-a operand")).expect("three fields");
        assert_eq!(module, b"caf\xe9");
        let atom = encode_rpc_atom(&module).expect("latin-1 atom");
        let codepoints: Vec<u32> = atom.as_str().chars().map(u32::from).collect();
        assert_eq!(codepoints, vec![99, 97, 102, 0xe9]);
        let atom = encode_rpc_atom(&function).expect("latin-1 atom");
        assert_eq!(atom.as_str().chars().last().map(u32::from), Some(0xe9));
    }

    #[test]
    fn module_name_comes_from_the_module_attribute() {
        assert_eq!(
            module_name_of(b"-module( my_mod ).\n-export([]).\n").as_deref(),
            Some("my_mod")
        );
        assert_eq!(module_name_of(b"no attribute here"), None);
    }

    #[test]
    fn short_names_stop_at_the_first_dot() {
        assert_eq!(shorten_host("host.example.com", false), "host");
        assert_eq!(shorten_host("host.example.com", true), "host.example.com");
    }

    #[test]
    fn address_and_timeout_ranges_are_rejected() {
        let stop = |args: &[&str]| {
            let owned = os_args(args);
            matches!(parse("erl_call", &owned), Parsed::Stop(_))
        };
        assert!(stop(&["-address", "0"]));
        assert!(stop(&["-address", "65536"]));
        assert!(stop(&["-address", "notaport"]));
        assert!(stop(&["-timeout", "0"]));
        assert!(stop(&["-timeout", "1048576"]));
        // A three-character switch is an illegal argument, not a near-miss.
        assert!(stop(&["-sn", "x"]));
        assert!(stop(&["notaflag"]));
    }

    #[test]
    fn port_only_address_keeps_an_earlier_host() {
        let parsed = |args: &[&str]| {
            let owned = os_args(args);
            let Parsed::Go(flags) = parse("erl_call", &owned) else {
                panic!("{args:?} must parse");
            };
            flags
        };
        let flags = parsed(&["-address", "first:1111", "-address", "2222"]);
        assert_eq!(flags.hostname.as_deref(), Some("first"));
        assert_eq!(flags.port, Some(2222));
        // An empty host is "no host" as well: only a nonempty one replaces.
        let flags = parsed(&["-address", "first:1111", "-address", ":3333"]);
        assert_eq!(flags.hostname.as_deref(), Some("first"));
        let flags = parsed(&["-address", "first:1111", "-address", "second:4444"]);
        assert_eq!(flags.hostname.as_deref(), Some("second"));
    }

    /// A resolver that knows one alias and reports its canonical name.
    fn alias_lookup(host: &str) -> Option<String> {
        match host {
            "alias.example" => Some("real.example.com".to_owned()),
            "me" => Some("me".to_owned()),
            _ => None,
        }
    }

    fn flags_of(args: &[&str]) -> Flags {
        let owned = os_args(args);
        let Parsed::Go(flags) = parse("erl_call", &owned) else {
            panic!("{args:?} must parse");
        };
        *flags
    }

    fn resolving_local() -> LocalHost {
        LocalHost {
            name: "me".to_owned(),
            fallback: false,
        }
    }

    #[test]
    fn target_host_is_the_canonical_name_shortened_for_the_node_name() {
        let short = peer_target(
            &flags_of(&["-sname", "peer@alias.example"]),
            &resolving_local(),
            alias_lookup,
        )
        .expect("alias resolves");
        assert_eq!(
            short,
            PeerTarget {
                alive: "peer".to_owned(),
                host: "real".to_owned(),
                dial_host: "real".to_owned(),
                loopback: false,
            }
        );
        let long = peer_target(
            &flags_of(&["-name", "peer@alias.example"]),
            &resolving_local(),
            alias_lookup,
        )
        .expect("alias resolves");
        assert_eq!(long.host, "real.example.com");
        assert_eq!(long.dial_host, "real.example.com");
        let bare = peer_target(
            &flags_of(&["-sname", "peer"]),
            &resolving_local(),
            alias_lookup,
        )
        .expect("this host resolves");
        assert_eq!((bare.alive.as_str(), bare.host.as_str()), ("peer", "me"));
        // `-address` dials the host as given and has no node name to rewrite.
        let address = peer_target(
            &flags_of(&["-address", "alias.example:9"]),
            &resolving_local(),
            alias_lookup,
        )
        .expect("alias resolves");
        assert_eq!(address.dial_host, "alias.example");
        assert_eq!(address.alive, "");
    }

    #[test]
    fn unresolvable_target_is_reported_by_name() {
        let error = peer_target(
            &flags_of(&["-sname", "peer@nowhere.invalid"]),
            &resolving_local(),
            alias_lookup,
        )
        .expect_err("an unknown host must not resolve");
        assert_eq!(error, "nowhere.invalid");
    }

    #[test]
    fn loopback_fallback_is_only_for_this_host() {
        let unresolved_local = LocalHost {
            name: "me".to_owned(),
            fallback: true,
        };
        // This host, whose own name does not resolve: skip the lookup.
        let own = peer_target(&flags_of(&["-sname", "peer@me"]), &unresolved_local, |_| {
            None
        })
        .expect("the local fallback skips resolution");
        assert!(own.loopback);
        // Any other host still has to resolve, and never falls back.
        let other = peer_target(
            &flags_of(&["-sname", "peer@alias.example"]),
            &unresolved_local,
            alias_lookup,
        )
        .expect("alias resolves");
        assert!(!other.loopback);
        assert!(
            peer_target(
                &flags_of(&["-sname", "peer@nowhere.invalid"]),
                &unresolved_local,
                alias_lookup,
            )
            .is_err()
        );
    }

    #[test]
    fn dial_address_falls_back_to_loopback_only_for_the_local_fallback() {
        let target = |loopback| PeerTarget {
            alive: "peer".to_owned(),
            host: "real".to_owned(),
            dial_host: "real".to_owned(),
            loopback,
        };
        let remote: SocketAddr = "192.0.2.7:4369".parse().unwrap();
        let resolver = |host: &str, port: u16| {
            assert_eq!(host, "real", "the canonical host is what gets dialled");
            assert_eq!(port, 4369);
            Some(remote)
        };
        assert_eq!(target_address(&target(false), 4369, resolver), Some(remote));
        let down = |_: &str, _: u16| None;
        assert_eq!(target_address(&target(false), 4369, down), None);
        assert_eq!(
            target_address(&target(true), 4369, down),
            Some("127.0.0.1:4369".parse().unwrap())
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonical_name_is_the_third_column_of_the_first_ahosts_line() {
        let output = "192.0.2.7       STREAM real.example.com\n192.0.2.7       DGRAM  \n";
        assert_eq!(
            canonical_from_ahosts(output).as_deref(),
            Some("real.example.com")
        );
        assert_eq!(canonical_from_ahosts("192.0.2.7 STREAM\n"), None);
        assert_eq!(canonical_from_ahosts(""), None);
    }

    #[test]
    fn address_literals_and_localhost_resolve_to_themselves() {
        assert_eq!(canonical_host("127.0.0.1").as_deref(), Some("127.0.0.1"));
        assert!(canonical_host("localhost").is_some());
        assert_eq!(canonical_host("no-such-host.invalid"), None);
    }

    #[test]
    fn address_splits_host_from_port() {
        let args = os_args(&["-address", "myhost:36303"]);
        let Parsed::Go(flags) = parse("erl_call", &args) else {
            panic!("a valid -address must parse");
        };
        assert_eq!(flags.port, Some(36303));
        assert_eq!(flags.hostname.as_deref(), Some("myhost"));
    }

    #[test]
    fn cookie_is_forgotten_when_dash_c_was_not_given() {
        let args = os_args(&["-sname", "node"]);
        let Parsed::Go(flags) = parse("erl_call", &args) else {
            panic!("a bare -sname must parse");
        };
        assert!(flags.cookie.is_none());

        // An empty `-c ''` is still an explicit cookie.
        let args = os_args(&["-sname", "node", "-c", ""]);
        let Parsed::Go(flags) = parse("erl_call", &args) else {
            panic!("-c with an empty value must parse");
        };
        assert_eq!(flags.cookie.as_deref(), Some(""));
    }

    fn flags_without_cookie() -> Box<Flags> {
        let Parsed::Go(flags) = parse("erl_call", &os_args(&["-sname", "node"])) else {
            panic!("a bare -sname must parse");
        };
        flags
    }

    fn read_home_cookie(home: &std::path::Path) -> Result<String, String> {
        read_ei_cookie(Some(home.as_os_str()))
    }

    #[test]
    fn missing_default_cookie_is_an_error_not_an_empty_cookie() {
        let home = tempfile::TempDir::new().unwrap();
        let read = || read_home_cookie(home.path());
        let error = resolve_cookie(&flags_without_cookie(), read).unwrap_err();
        assert!(error.contains("can't open cookie file"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn default_cookie_is_read_without_a_mode_check_and_stops_at_the_line_end() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::TempDir::new().unwrap();
        let path = home.path().join(".erlang.cookie");
        std::fs::write(&path, b"s3cret").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read_home_cookie(home.path()).unwrap(), "s3cret");

        std::fs::write(&path, b"s3cret\r\nmore\n").unwrap();
        assert_eq!(read_home_cookie(home.path()).unwrap(), "s3cret");
        std::fs::write(&path, b"abc\nignored").unwrap();
        assert_eq!(read_home_cookie(home.path()).unwrap(), "abc");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_or_oversized_default_cookie_fails_without_echoing_bytes() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::TempDir::new().unwrap();
        let path = home.path().join(".erlang.cookie");

        std::fs::write(&path, b"s3cr\xffet").unwrap();
        let error = read_home_cookie(home.path()).unwrap_err();
        assert!(error.contains("not valid UTF-8"), "{error}");
        assert!(!error.contains("s3cr"), "{error}");

        std::fs::write(&path, vec![b'x'; EI_MAX_COOKIE_SIZE + 1]).unwrap();
        assert!(
            read_home_cookie(home.path())
                .unwrap_err()
                .contains("too long")
        );
        let mut padded = vec![b'x'; EI_MAX_COOKIE_SIZE];
        padded.push(b'\n');
        std::fs::write(&path, padded).unwrap();
        assert_eq!(
            read_home_cookie(home.path()).unwrap().len(),
            EI_MAX_COOKIE_SIZE
        );

        std::fs::write(&path, b"s3cret").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything; only assert the failure when the mode applies.
        if std::fs::File::open(&path).is_err() {
            let error = read_home_cookie(home.path()).unwrap_err();
            assert!(error.contains("can't open cookie file"), "{error}");
            assert!(!error.contains("s3cret"), "{error}");
        }
    }

    #[test]
    fn explicit_cookie_never_consults_the_default_reader() {
        let Parsed::Go(flags) = parse("erl_call", &os_args(&["-sname", "node", "-c", "abc"]))
        else {
            panic!("-c must parse");
        };
        let cookie = resolve_cookie(&flags, || panic!("the default reader must not run"));
        assert_eq!(cookie.unwrap(), "abc");
    }

    #[test]
    fn stdin_collection_stops_at_its_bound() {
        assert_eq!(read_bounded(&b"abcd"[..], 4).ok(), Some(b"abcd".to_vec()));
        assert!(read_bounded(&b"abcde"[..], 4).is_err());
        assert_eq!(read_bounded(&b""[..], 0).ok(), Some(Vec::new()));
    }

    #[test]
    fn startup_wait_spends_the_outer_budget_on_a_silent_connection() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        // Connects and then says nothing: the sign-on read must give up with
        // the outer wait, not after a fixed second of its own.
        let _silent = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let started = Instant::now();
        let result = wait_for_erlang(&listener, 4242, Duration::from_millis(200));
        assert_eq!(result, Err(ERL_S_TIMEOUT));
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "waited {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn startup_wait_accepts_the_magic_number() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        client.write_all(b"4242").unwrap();
        assert_eq!(
            wait_for_erlang(&listener, 4242, Duration::from_secs(5)),
            Ok(())
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_node_that_never_reported_back_is_killed_and_reaped() {
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        kill_child(child).unwrap();
        // Reaped, not left a zombie: its /proc entry is gone.
        assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
    }

    #[test]
    fn rpc_atom_uses_latin1_byte_semantics_and_255_byte_cap() {
        // ASCII passes through unchanged.
        let ascii = encode_rpc_atom(b"erlang").expect("ascii atom");
        assert_eq!(ascii.as_str(), "erlang");

        // Non-ASCII UTF-8 bytes map 1:1 to Latin-1 codepoints, matching ei_x_encode_atom.
        let latin1 = encode_rpc_atom("caf\u{00e9}".as_bytes()).expect("latin1 atom");
        let codepoints: Vec<u32> = latin1.as_str().chars().map(u32::from).collect();
        assert_eq!(codepoints, vec![99, 97, 102, 0xc3, 0xa9]);

        // Exactly 255 bytes succeeds; 256 bytes fails even if fewer than 255 Unicode chars.
        let max_ascii = "a".repeat(255);
        assert!(encode_rpc_atom(max_ascii.as_bytes()).is_ok());
        let over_ascii = "a".repeat(256);
        assert!(encode_rpc_atom(over_ascii.as_bytes()).is_err());
        let over_utf8_bytes = "\u{00e9}".repeat(128); // 128 chars, 256 UTF-8 bytes
        assert!(encode_rpc_atom(over_utf8_bytes.as_bytes()).is_err());
    }

    #[test]
    fn c_stdout_truncation_stops_at_first_nul_byte() {
        assert_eq!(truncate_c_stdout(b""), b"");
        assert_eq!(truncate_c_stdout(b"hello"), b"hello");
        assert_eq!(truncate_c_stdout(b"\0hidden"), b"");
        assert_eq!(truncate_c_stdout(b"ab\0cd"), b"ab");
        assert_eq!(truncate_c_stdout(b"ab\0c\0d"), b"ab");
        assert_eq!(truncate_c_stdout(b"\xff\xfe\0tail"), b"\xff\xfe");
    }

    #[test]
    fn fetch_stdout_with_embedded_nul_matches_pinned_otp_erl_call() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("pinned OTP installation required");
        otp.require_canonical_beam()
            .expect("canonical C BEAM required for erl_call differential");
        let otp_root = otp.root();
        let erl_bin = otp.executable("erl").expect("pinned erl executable");
        let otp_erl_call = std::fs::read_dir(otp_root.join("lib"))
            .expect("read OTP lib dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("erl_interface-"))
            })
            .map(|p| p.join("bin").join("erl_call"))
            .expect("erl_interface/bin/erl_call in pinned OTP");

        let host = local_host(false, canonical_host)
            .expect("local short hostname")
            .name;
        let unique = format!(
            "dream_ec_nul_{}_{}",
            std::process::id(),
            seconds_since_epoch() % 100_000
        );
        let cookie = "dream_ec_nul_ck";
        let peer_nodename = format!("{unique}@{host}");

        let mut peer_cmd = Command::new(&erl_bin);
        peer_cmd.args(["-sname", &unique, "-setcookie", cookie, "-noshell"]);
        let _node = dreamvm_test_toolchain::spawn_bounded(&mut peer_cmd);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let flags = Flags {
            cookie: Some(cookie.to_owned()),
            node: Some(unique.clone()),
            fetch_stdout: true,
            print_result_term: false,
            ..Flags::default()
        };

        let target = PeerTarget {
            alive: unique.clone(),
            host: host.clone(),
            dial_host: host.clone(),
            loopback: false,
        };
        let mut session = rt.block_on(async {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match dial(
                    &flags,
                    &format!("c19@{host}"),
                    &peer_nodename,
                    &target,
                    cookie,
                )
                .await
                {
                    Ok(session) => break session,
                    Err(()) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Err(()) => panic!("timed out connecting to OTP peer {peer_nodename}"),
                }
            }
        });

        let eval_src = b"io:put_chars(<<\"ab\", 0, \"cd\">>), ok.\n";

        // 1. Pinned OTP erl_call stdout bytes.
        let mut otp_child = Command::new(&otp_erl_call)
            .args([
                "-sname",
                &unique,
                "-c",
                cookie,
                "-fetch_stdout",
                "-no_result_term",
                "-e",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn OTP erl_call");
        otp_child
            .stdin
            .take()
            .expect("stdin pipe")
            .write_all(eval_src)
            .expect("write eval expr");
        let otp_out = otp_child.wait_with_output().expect("wait OTP erl_call");
        assert!(
            otp_out.status.success(),
            "OTP erl_call failed: {}",
            String::from_utf8_lossy(&otp_out.stderr)
        );
        assert_eq!(otp_out.stdout, b"ab");

        // 2. DREAM Session::call_with_stdout against the exact same live OTP node.
        let mut dream_stdout = Vec::new();
        rt.block_on(async {
            let args = list(vec![Term::Binary(eval_src.to_vec())]);
            session
                .call_with_stdout("erl_eval", "eval_str", args, true, &mut dream_stdout)
                .await
                .expect("DREAM rpc call");
        });
        assert_eq!(
            dream_stdout, otp_out.stdout,
            "DREAM erl_call stdout must match OTP erl_call byte-for-byte on embedded NUL"
        );
    }
}
