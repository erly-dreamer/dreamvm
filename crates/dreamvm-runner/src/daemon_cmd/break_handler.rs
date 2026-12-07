//! The ERTS break handler: SIGINT raises the `BREAK:` menu
//! (`erts/emulator/beam/break.c::do_break`, `sys/unix/sys.c`).
//!
//! The first SIGINT requests a break; a second one while the break is
//! pending exits the emulator, as `sys.c::break_requested` does. The menu
//! runs on its own thread with the terminal back in the mode it had when the
//! emulator started (`erts_do_break_handling`), so keys arrive as a line, the
//! way `sys_get_key` reads them. While the menu owns standard input the BEAM
//! tty reader is paused, which stands in for OTP blocking every scheduler.
//!
//! `+Bi` ignores SIGINT, SIGQUIT and SIGTSTP (`erts_set_ignore_break`), `+Bd`
//! and `+B` install no break handler, and `+Bc` disables the terminal's
//! interrupt character so Ctrl-C reaches the shell (`erts_replace_intr`).

use std::fmt::Write as _;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use dreamvm_core_actor::{DetachedTerm, PidSlotDirectory, SignalEnvelope};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_host_runtime::config::{BreakMode, CrashdumpConfig};
use dreamvm_resources::os_signal::{Disposition, OsSignal, OsSignalOwner, SignalTrap};
use rustix::io::FdFlags;
use rustix::termios::{self, OptionalActions, SpecialCodeIndex, Termios};

const HELP: &str = "BREAK: (a)bort (A)bort with dump (c)ontinue (p)roc info (i)nfo\n       (l)oaded (v)ersion (k)ill (D)b-tables (d)istribution\n";

/// What the break menu reads about the running VM.
pub(crate) struct BreakVm {
    pub(crate) dir: Arc<PidSlotDirectory>,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) code: dreamvm_core_exec::CodeServerView,
    #[cfg(feature = "ets")]
    pub(crate) ets: Arc<dreamvm_ets::registry::CoreEtsRegistry>,
    #[cfg(feature = "ports")]
    pub(crate) ports: Arc<dreamvm_bif_io::core_port_host::CorePortHost>,
}

/// What the break menu reads about the running VM, and how a fatal `A` dumps.
struct BreakState {
    vm: BreakVm,
    /// Where and how the menu's crash dump is written, and whether it is.
    crashdump: CrashdumpConfig,
}

/// What the break worker is doing. SIGINT admission and the worker's
/// lifecycle share one value under one lock, so no transition has a window in
/// which a signal is seen by one side and missed by the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Waiting for a SIGINT.
    Idle,
    /// A SIGINT asked for the menu; a second one exits the emulator.
    Pending,
    /// The menu owns standard input; a SIGINT exits the emulator.
    Menu,
    /// The handler was dropped; no menu opens and the worker ends.
    Stopped,
}

/// What a SIGINT does (`sys.c::break_requested`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Interrupt {
    /// The menu was requested.
    Queued,
    /// A break was already requested or open: exit the emulator.
    Exit,
    /// The handler is stopped.
    Ignored,
}

/// The break worker's phase, its menu input, and the pipe that cancels a menu
/// waiting on that input.
struct Control {
    phase: Mutex<Phase>,
    wake: Condvar,
    /// The descriptor the menu reads keys from.
    input: Box<dyn AsFd + Send + Sync>,
    cancel_rx: OwnedFd,
    cancel_tx: OwnedFd,
}

impl Control {
    fn new(input: Box<dyn AsFd + Send + Sync>) -> rustix::io::Result<Self> {
        let (cancel_rx, cancel_tx) = rustix::pipe::pipe()?;
        // `pipe_with` is not portable (macOS has no `pipe2`).
        rustix::io::fcntl_setfd(&cancel_rx, FdFlags::CLOEXEC)?;
        rustix::io::fcntl_setfd(&cancel_tx, FdFlags::CLOEXEC)?;
        Ok(Self {
            phase: Mutex::new(Phase::Idle),
            wake: Condvar::new(),
            input,
            cancel_rx,
            cancel_tx,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Admits a SIGINT.
    fn interrupt(&self) -> Interrupt {
        let mut phase = self.lock();
        match *phase {
            Phase::Idle => {
                *phase = Phase::Pending;
                self.wake.notify_one();
                Interrupt::Queued
            }
            Phase::Pending | Phase::Menu => Interrupt::Exit,
            Phase::Stopped => Interrupt::Ignored,
        }
    }

    /// Blocks until a menu is requested and enters it, or returns `false` once
    /// the handler is stopped.
    fn wait_for_menu(&self) -> bool {
        let mut phase = self.lock();
        loop {
            match *phase {
                Phase::Idle | Phase::Menu => {
                    phase = self
                        .wake
                        .wait(phase)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                Phase::Pending => {
                    *phase = Phase::Menu;
                    return true;
                }
                Phase::Stopped => return false,
            }
        }
    }

    /// Leaves the menu, so the next SIGINT requests another.
    fn menu_closed(&self) {
        let mut phase = self.lock();
        if *phase == Phase::Menu {
            *phase = Phase::Idle;
        }
    }

    /// Stops the worker and wakes a menu that is waiting for a key. The wake
    /// byte stays in the pipe, so a menu that has not started waiting yet sees
    /// it too.
    fn stop(&self) {
        *self.lock() = Phase::Stopped;
        self.wake.notify_one();
        let _ = rustix::io::write(&self.cancel_tx, &[0]);
    }

    /// `sys_get_key(0)`: the first byte of one read, `Eof` at end of input,
    /// or `Cancelled` once the handler is stopped.
    fn get_key(&self) -> Key {
        let input = self.input.as_fd();
        next_key(
            || {
                use rustix::event::{PollFd, PollFlags};
                let mut fds = [
                    PollFd::new(&self.cancel_rx, PollFlags::IN),
                    PollFd::new(&input, PollFlags::IN | PollFlags::HUP),
                ];
                rustix::event::poll(&mut fds, None)?;
                Ok(if fds[0].revents().is_empty() {
                    Wake::Input
                } else {
                    Wake::Cancel
                })
            },
            |buf| rustix::io::read(input, buf),
        )
    }
}

/// The break handler's SIGINT trap and worker thread.
///
/// Dropping it stops the trap, wakes a menu that is waiting for a key, and
/// joins the worker, so no menu outlives the VM it reads.
pub(super) struct BreakHandler {
    trap: Option<SignalTrap>,
    control: Arc<Control>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for BreakHandler {
    fn drop(&mut self) {
        drop(self.trap.take());
        self.control.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Applies the `+B` mode and, unless it disables the handler, traps SIGINT
/// for the break menu. Returns the handler, which must live as long as the VM.
pub(super) fn install(
    owner: &OsSignalOwner,
    mode: Option<BreakMode>,
    vm: BreakVm,
    crashdump: CrashdumpConfig,
) -> Option<BreakHandler> {
    let stdin = rustix::stdio::stdin();
    let initial_tty = termios::tcgetattr(stdin).ok();
    match mode {
        // `+Bi`: erts_set_ignore_break.
        Some(BreakMode::Ignore) => {
            for signal in [OsSignal::Int, OsSignal::Quit, OsSignal::Tstp] {
                match owner.set_disposition(signal, Disposition::Ignore) {
                    Ok(()) | Err(dreamvm_resources::os_signal::SetError::Unsupported(_)) => {}
                    Err(error) => {
                        tracing::warn!("cannot ignore {}: {error}", signal.name());
                    }
                }
            }
            return None;
        }
        // `+Bd`: no break handler, and so no SIGQUIT handler either.
        Some(BreakMode::Default) => {
            match owner.set_disposition(OsSignal::Quit, Disposition::Default) {
                Ok(()) | Err(dreamvm_resources::os_signal::SetError::Unsupported(_)) => {}
                Err(error) => {
                    tracing::warn!(
                        "cannot restore the default {} action: {error}",
                        OsSignal::Quit.name()
                    );
                }
            }
            return None;
        }
        // `+Bc`: erts_replace_intr, after the handler below is installed.
        Some(BreakMode::Cooperative) => {
            if let Some(mut mode) = initial_tty.clone() {
                mode.special_codes[SpecialCodeIndex::VINTR] = 0;
                let _ = termios::tcsetattr(stdin, OptionalActions::Now, &mode);
            }
        }
        None => {}
    }

    let control = match Control::new(Box::new(std::io::stdin())) {
        Ok(control) => Arc::new(control),
        Err(error) => {
            tracing::warn!("break handler wake pipe could not be created: {error}");
            return None;
        }
    };
    let state = BreakState { vm, crashdump };
    let worker = match spawn_worker(Arc::clone(&control), initial_tty, move |control| {
        do_break(&state, control);
    }) {
        Ok(worker) => worker,
        Err(error) => {
            // A missing break handler is a degraded mode, not a startup abort:
            // report it so it is not mistaken for an intentional `+B` disablement.
            tracing::warn!("break handler thread could not start: {error}");
            return None;
        }
    };
    let requests = Arc::clone(&control);
    let trap = owner.trap(OsSignal::Int, move |_, _| {
        // sys.c::break_requested: a second request exits at once.
        if requests.interrupt() == Interrupt::Exit {
            exit(ERTS_INTR_EXIT_STATUS);
        }
    });
    let trap = match trap {
        Ok(trap) => Some(trap),
        Err(error) => {
            tracing::warn!("SIGINT break trap not available: {error}");
            None
        }
    };
    // Without a trap the worker would only wait, so the handler still owns and
    // ends it.
    Some(BreakHandler {
        trap,
        control,
        worker: Some(worker),
    })
}

/// `erts_exit(ERTS_INTR_EXIT, "")` exits with status 0 (`erl_init.c`).
const ERTS_INTR_EXIT_STATUS: i32 = 0;

fn exit(code: i32) -> ! {
    dreamvm_bif_stdlib::prim_tty::force_restore_tty();
    dreamvm_resources::process_exit::exit(code)
}

fn spawn_worker(
    control: Arc<Control>,
    initial_tty: Option<Termios>,
    mut menu: impl FnMut(&Control) + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("dream-break".to_owned())
        .spawn(move || run_worker(&control, initial_tty.as_ref(), &mut menu))
}

/// Opens `menu` for each admitted SIGINT, with the terminal back in
/// `initial_tty` (`erts_do_break_handling`), until the handler is stopped.
fn run_worker(control: &Control, initial_tty: Option<&Termios>, menu: &mut dyn FnMut(&Control)) {
    while control.wait_for_menu() {
        dreamvm_bif_stdlib::prim_tty::set_break_active(true);
        let stdin = rustix::stdio::stdin();
        let saved = initial_tty.and_then(|initial| {
            let current = termios::tcgetattr(stdin).ok()?;
            termios::tcsetattr(stdin, OptionalActions::Now, initial).ok()?;
            Some(current)
        });
        menu(control);
        if let Some(saved) = saved {
            let _ = termios::tcsetattr(stdin, OptionalActions::Now, &saved);
        }
        dreamvm_bif_stdlib::prim_tty::set_break_active(false);
        control.menu_closed();
    }
}

/// Writes `text` to stdout as `erts_printf` does: a newline becomes CR LF on
/// a terminal.
fn print(text: &str) {
    let stdout = rustix::stdio::stdout();
    let bytes = if termios::isatty(stdout) {
        text.replace('\n', "\r\n").into_bytes()
    } else {
        text.as_bytes().to_vec()
    };
    write_all(stdout, &bytes);
}

fn write_all(fd: BorrowedFd<'_>, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        match rustix::io::write(fd, bytes) {
            Ok(0) => return,
            Ok(n) => bytes = &bytes[n..],
            Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => {}
            Err(_) => return,
        }
    }
}

/// What a menu key wait produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Byte(u8),
    /// End of input, or an input error.
    Eof,
    /// The handler was stopped while the menu waited.
    Cancelled,
}

/// What ended a wait for a key.
enum Wake {
    Input,
    Cancel,
}

/// Waits until input is ready with `wait`, then reads it with `read`. Only a
/// completed wait leads to a read, as `sys.c` reads only after `select`
/// succeeds; an interrupted one waits again.
fn next_key(
    mut wait: impl FnMut() -> rustix::io::Result<Wake>,
    mut read: impl FnMut(&mut [u8]) -> rustix::io::Result<usize>,
) -> Key {
    let mut buf = [0u8; 64];
    loop {
        match wait() {
            Ok(Wake::Input) => {}
            Ok(Wake::Cancel) => return Key::Cancelled,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return Key::Eof,
        }
        match read(&mut buf) {
            Ok(0) => return Key::Eof,
            Ok(_) => return Key::Byte(buf[0]),
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
            Err(_) => return Key::Eof,
        }
    }
}

fn do_break(state: &BreakState, control: &Control) {
    let tty = termios::isatty(control.input.as_fd()) && termios::isatty(rustix::stdio::stdout());
    let clearscreen = if tty { "\x1b[J" } else { "" };
    print(&format!("\n{clearscreen}{HELP}"));
    loop {
        let key = match control.get_key() {
            Key::Byte(key) => key,
            Key::Eof => exit(0),
            Key::Cancelled => return,
        };
        match key {
            b'q' | b'a' | b'*' => exit(0),
            b'A' => {
                print("Crash dump requested by user\n");
                // Like every other dump entry point, a disabled or zero-budget
                // configuration writes nothing; a positive budget is enforced
                // from before the dump is built, as OTP arms its alarm first.
                let dump = &state.crashdump;
                if dump.enabled {
                    crate::daemon_cmd::write_fatal_crashdump_now(
                        "Crash dump requested by user",
                        dump.path.as_deref(),
                        dump.dump_seconds,
                        dump.format,
                    );
                }
                // ERTS_ERROR_EXIT: the crash dump, then abort().
                dreamvm_bif_stdlib::prim_tty::force_restore_tty();
                dreamvm_resources::process_exit::abort();
            }
            b'c' | b'm' => return,
            b'p' => {
                for pid in live_pids(&state.vm) {
                    print(&process_info(&state.vm, pid));
                }
                // `break.c::process_info` ends with the ports.
                print(&port_info(&state.vm));
                return;
            }
            b'o' => {
                print(&port_info(&state.vm));
                return;
            }
            b'D' => {
                print(&db_info(&state.vm));
                return;
            }
            b'i' => {
                print(&info(&state.vm));
                return;
            }
            b'l' => {
                print(&loaded(&state.vm));
                return;
            }
            b'v' => {
                print(&format!(
                    "Erlang (BEAM) emulator version {}\n",
                    dreamvm_host_runtime::config::PINNED_ERTS_VERSION
                ));
                return;
            }
            b'd' => {
                print(&distribution_info(&state.vm));
                return;
            }
            b'k' => {
                process_killer(&state.vm, control);
                return;
            }
            b'\n' => {}
            other => print(&format!(
                "Invalid option '{}'. Please enter one of the following:\n{HELP}",
                char::from(other)
            )),
        }
    }
}

fn live_pids(vm: &BreakVm) -> Vec<RawWord> {
    let mut pids = vm.dir.all_live_pids();
    pids.sort_by_key(|pid| pid_pair(*pid));
    pids
}

/// `(Number, Serial)` as `erlang:pid_to_list/1` renders a local pid.
fn pid_pair(pid: RawWord) -> (u32, u32) {
    pid.local_pid_numbers().unwrap_or((0, 0))
}

fn pid_text(pid: RawWord) -> String {
    let (number, serial) = pid_pair(pid);
    format!("<0.{number}.{serial}>")
}

/// An atom as `%T` prints it.
fn atom_text(vm: &BreakVm, atom: u32) -> String {
    match vm.atoms.resolve(atom) {
        Some(name) => quote_atom(&name),
        None => format!("<bad atom index: {atom}>"),
    }
}

/// `erl_printf_term.c::print_atom_name`: single quotes unless the atom starts
/// with a lowercase Latin-1 letter and continues with Latin-1 letters, digits
/// and `_`; inside them `'` and `\` are backslashed, the C escapes are used
/// where they exist, and other control characters are octal.
fn quote_atom(name: &str) -> String {
    const fn lower(c: char) -> bool {
        matches!(c, 'a'..='z' | '\u{df}'..='\u{ff}') && c != '\u{f7}'
    }
    const fn alphanumeric(c: char) -> bool {
        c.is_ascii_digit()
            || lower(c)
            || matches!(c, 'A'..='Z' | '\u{c0}'..='\u{de}') && c != '\u{d7}'
    }
    let mut chars = name.chars();
    let plain = chars.next().is_some_and(lower) && chars.all(|c| alphanumeric(c) || c == '_');
    if plain {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push('\'');
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            c if c < ' ' || ('\u{80}'..='\u{9f}').contains(&c) => {
                let _ = write!(out, "\\{:03o}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// `break.c::print_process_info`, with the fields the directory records.
fn process_info(vm: &BreakVm, pid: RawWord) -> String {
    let mut out = format!("=proc:{}\nState: Waiting\n", pid_text(pid));
    if let Some(name) = vm.dir.registered_name_of(pid) {
        let _ = writeln!(out, "Name: {}", atom_text(vm, name));
    }
    if let Some(slot) = vm.dir.slot_for_pid(pid) {
        let packed = slot.cur_mfa_packed.load(Ordering::Acquire);
        if packed != 0 {
            let arity = (packed >> 48) & 0xFF;
            let module = ((packed >> 24) & 0xFF_FFFF) as u32;
            let function = (packed & 0xFF_FFFF) as u32;
            let _ = writeln!(
                out,
                "Current call: {}:{}/{arity}",
                atom_text(vm, module),
                atom_text(vm, function)
            );
        }
        let _ = writeln!(
            out,
            "Message queue length: {}",
            slot.msg_queue_len.load(Ordering::Acquire)
        );
        let _ = writeln!(
            out,
            "Stack+heap: {}",
            slot.total_heap_words.load(Ordering::Acquire)
        );
    }
    out
}

/// `break.c::process_killer`: descending pid order (highest `(number, serial)`
/// first, as break.c's descending process-table walk lands), one key per
/// process.
fn process_killer(vm: &BreakVm, control: &Control) {
    print("\n\nProcess Information\n\n--------------------------------------------------\n");
    let mut pids = live_pids(vm);
    pids.reverse();
    for pid in pids {
        if !vm.dir.is_alive(pid) {
            continue;
        }
        print(&process_info(vm, pid));
        print("(k)ill (n)ext (r)eturn:\n");
        match control.get_key() {
            Key::Eof => exit(0),
            Key::Byte(b'k') => kill(vm, pid),
            Key::Byte(b'n') => {}
            Key::Byte(_) | Key::Cancelled => return,
        }
    }
}

/// A `kill` exit signal from `init`.
fn kill(vm: &BreakVm, pid: RawWord) {
    let from = vm
        .dir
        .whereis_name(vm.atoms.intern("init"))
        .unwrap_or(RawWord::nil());
    let mut owner = RegionOwner::with_capacity(4, 0);
    let reason = DetachedTerm::from_owner(&mut owner, RawWord::atom(vm.atoms.intern("kill")));
    let _ = vm.dir.send_signal(
        pid,
        SignalEnvelope::Exit {
            from,
            reason,
            linked: false,
            direct_kill: true,
            seq_token: None,
        },
    );
}

/// `break.c::loaded` for an interactive dump.
///
/// The byte counts sum each module's instruction storage and literal-pool
/// slots, a DREAM storage estimate rather than an OTP code-length comparison.
fn loaded(vm: &BreakVm) -> String {
    let cs = vm.code.current();
    let size = |m: &dreamvm_core_code::CodeModule| {
        m.insns.len() * std::mem::size_of::<dreamvm_core_code::Insn>()
            + m.literal_pool.len() * std::mem::size_of::<RawWord>()
    };
    let mut modules: Vec<(String, usize, usize)> = cs
        .loaded_module_atoms()
        .into_iter()
        .map(|atom| {
            let current = cs
                .active_id_of(atom)
                .and_then(|id| cs.get_by_id(id))
                .map_or(0, size);
            let old = cs.get_old(atom).map_or(0, |m| size(m));
            (atom_text(vm, atom), current, old)
        })
        .collect();
    modules.sort();
    let current: usize = modules.iter().map(|m| m.1).sum();
    let old: usize = modules.iter().map(|m| m.2).sum();
    let mut out = format!(
        "Current code: {current} bytes (instruction + literal storage, estimate)\n\
         Old code: {old} bytes (instruction + literal storage, estimate)\n"
    );
    for (name, current, old) in modules {
        if old == 0 {
            let _ = writeln!(out, "{name} {current}");
        } else {
            let _ = writeln!(out, "{name} {current} ({old} old)");
        }
    }
    out
}

/// `dist.c::distribution_info` for a node that is not distributed.
fn distribution_info(vm: &BreakVm) -> String {
    let node = atom_text(vm, vm.dir.local_node_atom());
    if vm.atoms.resolve(vm.dir.local_node_atom()).as_deref() == Some("nonode@nohost") {
        format!("=node:{node}\n=no_distribution\n")
    } else {
        format!("=node:{node}\nAlive but not holding any connections \n")
    }
}

/// `erl_db.c::db_info` with every table shown.
#[cfg(feature = "ets")]
fn db_info(vm: &BreakVm) -> String {
    use dreamvm_ets::{AccessMode, TableType};

    let mut out = String::new();
    for table in vm.ets.tables() {
        let name = atom_text(vm, table.name_atom());
        let tid = if table.named_table() {
            name.clone()
        } else {
            format!("#Ref<0.0.0.{}>", table.tid_ref_id())
        };
        let kind = match table.table_type() {
            TableType::Set => "set",
            TableType::OrderedSet => "ordered_set",
            TableType::Bag => "bag",
            TableType::DuplicateBag => "duplicate_bag",
        };
        let protection = match table.access() {
            AccessMode::Public => "public",
            AccessMode::Protected => "protected",
            AccessMode::Private => "private",
        };
        let write = write_concurrency_text(table.write_concurrency());
        let _ = write!(
            out,
            "=ets:{}\nSlot: {}\nTable: {tid}\nName: {name}\nObjects: {}\nWords: {}\n\
             Type: {kind}\nProtection: {protection}\nCompressed: {}\n\
             Write Concurrency: {write}\nRead Concurrency: {}\n",
            pid_text(table.owner_pid()),
            table.tid_ref_id(),
            table.len(),
            table.memory_words(),
            table.compressed(),
            table.read_concurrency(),
        );
    }
    out
}

/// `ets:info(T, write_concurrency)` as `erl_db.c::print_table` prints it.
#[cfg(feature = "ets")]
fn write_concurrency_text(mode: dreamvm_ets::WriteConcurrency) -> String {
    use dreamvm_ets::WriteConcurrency;

    match mode {
        WriteConcurrency::Off => "false".to_owned(),
        WriteConcurrency::On => "true".to_owned(),
        WriteConcurrency::Auto => "auto".to_owned(),
        WriteConcurrency::ExplicitLocks(locks) => {
            format!("{{debug_hash_fixed_number_of_locks,{locks}}}")
        }
    }
}

#[cfg(not(feature = "ets"))]
fn db_info(_vm: &BreakVm) -> String {
    String::new()
}

/// `io.c::print_port_info` for the ports DREAM records.
#[cfg(feature = "ports")]
fn port_info(vm: &BreakVm) -> String {
    let mut out = String::new();
    for port in vm.ports.live_ports() {
        let Some(info) = vm.ports.port_info(port) else {
            continue;
        };
        let _ = writeln!(out, "=port:#Port<0.{}>", info.local_id);
        let _ = writeln!(out, "Slot: {}", info.local_id);
        if info.connected_owner.as_pid().is_some() {
            let _ = writeln!(out, "Connected: {}", pid_text(info.connected_owner));
        }
        if !info.links.is_empty() {
            let links: Vec<String> = info.links.iter().map(|p| pid_text(*p)).collect();
            let _ = writeln!(out, "Links: {}", links.join(","));
        }
    }
    out
}

#[cfg(not(feature = "ports"))]
fn port_info(_vm: &BreakVm) -> String {
    String::new()
}

/// `break.c::info`, from the counters DREAM keeps: `erts_memory`'s items as
/// `erlang:memory/0` reports them, and the atom and module tables' limit and
/// entries. The hash-table statistics, the export, register, fun, node and
/// distribution tables, and the allocator sections have no reader here.
fn info(vm: &BreakVm) -> String {
    let mut out = String::from("=memory\n");
    for (item, bytes) in dreamvm_core_exec::beam_ops::memory_items(&vm.dir, &vm.atoms) {
        let _ = writeln!(out, "{item}: {bytes}");
    }
    let _ = write!(
        out,
        "=index_table:atom_tab\nlimit: {}\nentries: {}\n",
        vm.atoms.limit().reported(),
        vm.atoms.count()
    );
    let _ = write!(
        out,
        "=index_table:module_code\nentries: {}\n",
        vm.code.current().loaded_module_atoms().len()
    );
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use rustix::io::Errno;

    use super::*;

    /// `print_atom_name` quotes what is not a lowercase Latin-1 word and
    /// escapes inside the quotes, so a printed name reads back unambiguously.
    #[test]
    fn atoms_print_quoted_and_escaped_like_erts() {
        for (name, printed) in [
            ("ok", "ok"),
            ("caf\u{e9}_2", "caf\u{e9}_2"),
            ("", "''"),
            ("Upper", "'Upper'"),
            ("nonode@nohost", "'nonode@nohost'"),
            ("two words", "'two words'"),
            ("o\u{f7}", "'o\u{f7}'"),
            ("it's", "'it\\'s'"),
            ("back\\slash", "'back\\\\slash'"),
            (
                "a\nb\tc\rd\u{c}e\u{8}f\u{b}g",
                "'a\\nb\\tc\\rd\\fe\\bf\\vg'",
            ),
            ("bell\u{7}\u{1b}", "'bell\\007\\033'"),
            ("c1\u{80}\u{9f}", "'c1\\200\\237'"),
            ("\u{3b1}", "'\u{3b1}'"),
        ] {
            assert_eq!(quote_atom(name), printed, "{name:?}");
        }
    }

    #[cfg(feature = "ets")]
    #[test]
    fn ets_write_concurrency_keeps_the_explicit_lock_count() {
        use dreamvm_ets::WriteConcurrency;

        let text = write_concurrency_text;
        assert_eq!(text(WriteConcurrency::Off), "false");
        assert_eq!(text(WriteConcurrency::On), "true");
        assert_eq!(text(WriteConcurrency::Auto), "auto");
        assert_eq!(
            text(WriteConcurrency::ExplicitLocks(64)),
            "{debug_hash_fixed_number_of_locks,64}"
        );
    }

    /// An interrupted wait waits again; it is not readiness, so nothing is
    /// read until a wait completes.
    #[test]
    fn an_interrupted_wait_does_not_read() {
        let waits = AtomicUsize::new(0);
        let key = next_key(
            || {
                if waits.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(Errno::INTR)
                } else {
                    Ok(Wake::Input)
                }
            },
            |buf| {
                assert_eq!(
                    waits.load(Ordering::SeqCst),
                    2,
                    "read before a wait completed"
                );
                buf[0] = b'p';
                Ok(1)
            },
        );
        assert_eq!(key, Key::Byte(b'p'));
    }

    #[test]
    fn key_reading_ends_at_end_of_input_and_on_errors() {
        let read = |first: rustix::io::Result<usize>| next_key(|| Ok(Wake::Input), |_| first);
        assert_eq!(read(Ok(0)), Key::Eof);
        assert_eq!(read(Err(Errno::IO)), Key::Eof);
        assert_eq!(next_key(|| Err(Errno::BADF), |_| Ok(1)), Key::Eof);
        let reads = AtomicUsize::new(0);
        let key = next_key(
            || Ok(Wake::Input),
            |buf| {
                if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(Errno::AGAIN);
                }
                buf[0] = b'c';
                Ok(1)
            },
        );
        assert_eq!(key, Key::Byte(b'c'));
    }

    #[test]
    fn a_cancelled_wait_reads_nothing() {
        let key = next_key(
            || Ok(Wake::Cancel),
            |_| panic!("a cancelled menu must not read"),
        );
        assert_eq!(key, Key::Cancelled);
    }

    fn pipe_control() -> (Arc<Control>, OwnedFd) {
        let (rx, tx) = rustix::pipe::pipe().unwrap();
        (Arc::new(Control::new(Box::new(rx)).unwrap()), tx)
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A menu that closes after one key, like `do_break`'s `c`, and otherwise
    /// waits on its input through the same cancellable read.
    fn key_menu(
        opened: &Arc<AtomicUsize>,
        cancelled: &Arc<AtomicUsize>,
    ) -> impl FnMut(&Control) + Send + 'static + use<> {
        let (opened, cancelled) = (Arc::clone(opened), Arc::clone(cancelled));
        move |control| {
            opened.fetch_add(1, Ordering::SeqCst);
            match control.get_key() {
                Key::Byte(_) => {}
                Key::Cancelled => {
                    cancelled.fetch_add(1, Ordering::SeqCst);
                }
                Key::Eof => panic!("the test keeps the input open"),
            }
        }
    }

    #[test]
    fn a_stopped_idle_worker_ends_and_can_be_joined() {
        let (control, input) = pipe_control();
        let (opened, cancelled) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let worker =
            spawn_worker(Arc::clone(&control), None, key_menu(&opened, &cancelled)).unwrap();
        for round in 1..=2 {
            assert_eq!(control.interrupt(), Interrupt::Queued);
            rustix::io::write(&input, b"c").unwrap();
            wait_until("the menu to close", || {
                opened.load(Ordering::SeqCst) == round && *control.lock() == Phase::Idle
            });
        }
        control.stop();
        worker.join().unwrap();
        assert_eq!(control.interrupt(), Interrupt::Ignored);
        assert_eq!(
            opened.load(Ordering::SeqCst),
            2,
            "a stopped handler opens no menu"
        );
        assert_eq!(cancelled.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_request_pending_at_stop_opens_no_menu() {
        let (control, _input) = pipe_control();
        assert_eq!(control.interrupt(), Interrupt::Queued);
        control.stop();
        let (opened, cancelled) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        spawn_worker(Arc::clone(&control), None, key_menu(&opened, &cancelled))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(opened.load(Ordering::SeqCst), 0);
    }

    /// Dropping the handler while a menu waits for a key wakes the menu and
    /// joins the worker; the input never delivers a key, so only the wake pipe
    /// can end the wait.
    #[test]
    fn dropping_the_handler_wakes_an_open_menu_and_joins_the_worker() {
        let (control, _input) = pipe_control();
        let (opened, cancelled) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let worker =
            spawn_worker(Arc::clone(&control), None, key_menu(&opened, &cancelled)).unwrap();
        let handler = BreakHandler {
            trap: None,
            control: Arc::clone(&control),
            worker: Some(worker),
        };
        assert_eq!(control.interrupt(), Interrupt::Queued);
        wait_until("the menu to open", || *control.lock() == Phase::Menu);
        let (done, joined) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(handler);
            let _ = done.send(());
        });
        joined
            .recv_timeout(Duration::from_secs(10))
            .expect("dropping the handler must not wait for the operator");
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
        assert_eq!(*control.lock(), Phase::Stopped);
    }

    /// A SIGINT while a break is pending or open exits; one that arrives right
    /// after the menu returns requests another menu instead of being lost.
    #[test]
    fn a_signal_after_the_menu_returns_requests_another_menu() {
        let control = Control::new(Box::new(std::io::stdin())).unwrap();
        assert_eq!(control.interrupt(), Interrupt::Queued);
        assert_eq!(control.interrupt(), Interrupt::Exit, "pending");
        assert!(control.wait_for_menu());
        assert_eq!(control.interrupt(), Interrupt::Exit, "open");
        control.menu_closed();
        assert_eq!(control.interrupt(), Interrupt::Queued, "after the menu");
        assert!(control.wait_for_menu());
        control.menu_closed();
        control.stop();
        assert_eq!(control.interrupt(), Interrupt::Ignored);
    }

    /// Signals racing a worker that opens and closes menus as fast as it can
    /// are each either queued into exactly one menu or rejected as a second
    /// request; none is queued and then dropped.
    #[test]
    fn every_queued_signal_opens_exactly_one_menu() {
        let (control, _input) = pipe_control();
        let menus = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&menus);
        let worker = spawn_worker(Arc::clone(&control), None, move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        let mut queued = 0;
        for _ in 0..5_000 {
            if control.interrupt() == Interrupt::Queued {
                queued += 1;
            }
        }
        wait_until("every queued menu to run", || {
            menus.load(Ordering::SeqCst) == queued && *control.lock() == Phase::Idle
        });
        control.stop();
        worker.join().unwrap();
        assert_eq!(menus.load(Ordering::SeqCst), queued);
    }
}
