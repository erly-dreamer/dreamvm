//! Selected support for OTP I/O and DREAM's no-TTY host sink.
//!
//! OTP `io.beam` owns ordinary request formatting and the I/O server
//! protocol. This module retains the VM-backed `io:printable_range/0` and
//! `prim_tty:isatty/1` NIFs, plus a private `dreamvm_user_io:host_write/2`
//! terminal for bytes the no-TTY server has already encoded.

#[cfg(feature = "term-heap-kernel-migration")]
use std::io::Write as _;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, NativeCall};
use erly_io_lib::PrintableRange;

// The selected no-TTY server calls this private BIF only after its BEAM
// encoding path has produced one whole-byte binary. Ordinary io:* requests
// keep their complete OTP BEAM bodies and io_request/io_reply protocol.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "dreamvm_user_io", name = "host_write", arity = 2, cost = 1)]
pub fn bif_dreamvm_user_io_host_write_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_bif_traits::{ExceptionSpec, NativeOutcome};
    let device = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) if atom.as_str() == "dreamvm_host_stdout" => HostSinkDevice::Stdout,
        Ok(Ok(Some(atom))) if atom.as_str() == "dreamvm_host_stderr" => HostSinkDevice::Stderr,
        Ok(Ok(_)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("an invalid private host sink leaves an exception terminal");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a failed private host sink projection leaves a terminal");
        }
    };
    NativeOutcome::YieldingBifStart(dreamvm_error::YieldingBifStart::new(HostSinkSeed {
        device,
        vm: crate::vm_registries::current_or_fallback(),
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum HostSinkDevice {
    Stdout,
    Stderr,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct HostSinkSeed {
    device: HostSinkDevice,
    vm: Arc<crate::vm_registries::VmRegistries>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::YieldingBifSeed for HostSinkSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<dreamvm_error::YieldingRootSeed> {
        (index == 0).then_some(dreamvm_error::YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[dreamvm_error::YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn dreamvm_error::YieldingBifContinuation>, dreamvm_error::YieldingResumeFailure>
    {
        let [source] = roots else {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(HostSinkContinuation {
            device: self.device,
            vm: self.vm,
            source: *source,
            length: None,
            offset: 0,
            bytes: Vec::new(),
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
const HOST_SINK_COPY_SLICE: usize = 32 * 1024;

#[cfg(feature = "term-heap-kernel-migration")]
struct HostSinkContinuation {
    device: HostSinkDevice,
    vm: Arc<crate::vm_registries::VmRegistries>,
    source: dreamvm_error::YieldingRootId,
    length: Option<usize>,
    offset: usize,
    bytes: Vec<u8>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl HostSinkContinuation {
    fn resume_inner(
        &mut self,
        context: &mut dreamvm_error::YieldingResumeContext<'_>,
    ) -> Result<dreamvm_error::YieldingBifStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingBifStep, YieldingResumeFailure};
        let length = match self.length {
            Some(length) => length,
            None => match context.binary_len(self.source)? {
                Some(length) => {
                    self.length = Some(length);
                    length
                }
                None => {
                    context.raise_badarg()?;
                    return Ok(YieldingBifStep::Complete { reductions: 1 });
                }
            },
        };
        let mut work = 0;
        while self.offset < length && work < HOST_SINK_COPY_SLICE {
            let take = (length - self.offset).min(HOST_SINK_COPY_SLICE - work);
            self.bytes
                .try_reserve(take)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            let before = self.bytes.len();
            match context.with_binary_window(self.source, self.offset, take, |window| {
                self.bytes.extend_from_slice(window);
            }) {
                Ok(Some(())) => {
                    self.offset += take;
                    work += take;
                }
                Ok(None) => {
                    self.bytes.truncate(before);
                    return Err(YieldingResumeFailure::Projection);
                }
                Err(error) => {
                    self.bytes.truncate(before);
                    return Err(error);
                }
            }
        }
        let reductions = u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX).max(1);
        if self.offset < length {
            return Ok(YieldingBifStep::Yielded { reductions });
        }
        let bytes = std::mem::take(&mut self.bytes);
        let device = self.device;
        let vm = Arc::clone(&self.vm);
        let future = Box::pin(async move {
            let completed = tokio::task::spawn_blocking(move || {
                let cooked = crate::prim_tty::cook_stdout_nl(&bytes);
                vm.add_io_output(cooked.len() as u64);
                match device {
                    HostSinkDevice::Stdout => {
                        let _ = std::io::stdout().write_all(&cooked);
                    }
                    HostSinkDevice::Stderr => {
                        let _ = std::io::stderr().write_all(&cooked);
                    }
                }
            })
            .await
            .is_ok();
            dreamvm_error::TrapCompletion::Resume(Box::new(HostSinkResumeRecipe { completed }))
        });
        Ok(YieldingBifStep::Trap { future, reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::YieldingBifContinuation for HostSinkContinuation {
    fn resume(
        &mut self,
        context: &mut dreamvm_error::YieldingResumeContext<'_>,
    ) -> Result<dreamvm_error::YieldingBifStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingBifStep, YieldingResumeFailure};
        match self.resume_inner(context) {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions: 1 }),
            other => other,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct HostSinkResumeRecipe {
    completed: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for HostSinkResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        if self.completed {
            context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            })
        } else {
            context.raise_term_or_retry(dreamvm_error::Class::Error, self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                builder.select_result(reason)
            })
        }
    }
}

/// Install the boot-resolved standard_io / standard_error default encoding.
///
/// This compatibility setter serves standalone callers and direct BIF tests;
/// the live daemon seeds its target scheduler's VM settings explicitly.
/// `unicode` is installed only when the active, *installed* locale's codeset is
/// UTF-8, matching OTP's `prim_tty:unicode/1` gate.
pub fn set_stdio_default_encoding_unicode(unicode: bool) {
    use dreamvm_resources::vm_settings::StdioEncoding;
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_stdio_encoding(if unicode {
            StdioEncoding::Unicode
        } else {
            StdioEncoding::Latin1
        });
    });
}

// Node-wide printable-character range (`+pc latin1|unicode`), surfaced by
// `io:printable_range/0` and consulted by the `~tp`/`~tP` string-vs-list
// heuristic. OTP fixes this once at boot from the `+pc` emulator flag and
// defaults to `latin1` (`erts/emulator/beam/erl_init.c`). DREAM's BIFs are pure
// functions that resolve the current VM's `VmSettings`, shared by all
// schedulers in that VM.

/// Install the boot-resolved printable range (`+pc latin1|unicode`).
///
/// This compatibility setter serves standalone callers and direct BIF tests;
/// the live daemon seeds its target scheduler's VM settings explicitly.
/// `unicode` widens the `~tp`/`~tP` printable-list heuristic to the full Unicode
/// set; `latin1` keeps it Latin-1.
pub fn set_printable_range_unicode(unicode: bool) {
    use dreamvm_resources::vm_settings::PrintableRange as VmPrintableRange;
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_printable_range(if unicode {
            VmPrintableRange::Unicode
        } else {
            VmPrintableRange::Latin1
        });
    });
}

/// The current VM's printable range. `Latin1` until its boot path installs a
/// `+pc unicode` resolution.
fn host_printable_range() -> PrintableRange {
    match dreamvm_resources::vm_settings::with_current_or_fallback(|s| s.printable_range()) {
        dreamvm_resources::vm_settings::PrintableRange::Unicode => PrintableRange::Unicode,
        dreamvm_resources::vm_settings::PrintableRange::Latin1 => PrintableRange::Latin1,
    }
}

/// Report the current VM's selected printable range as a caller-owned atom.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "io", name = "printable_range", arity = 0, cost = 1)]
pub fn bif_io_printable_range_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match host_printable_range() {
        PrintableRange::Unicode => "unicode",
        PrintableRange::Latin1 => "latin1",
    };
    let atom = erly_symbols::Atom::known(name);
    match call.return_atom(args, atom) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected printable range leaves the exception terminal available"),
    }
}

/// Query OTP's three standard descriptor names without detaching the argument.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "prim_tty", name = "isatty", arity = 1, cost = 1)]
pub fn bif_prim_tty_isatty_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let descriptor = match args.with_term_ref(0, |value| {
        value
            .as_atom()
            .map(|atom| match atom.as_ref().map(erly_symbols::Atom::as_str) {
                Some("stdin") => Some(0),
                Some("stdout") => Some(1),
                Some("stderr") => Some(2),
                _ => None,
            })
    }) {
        Ok(Ok(Some(descriptor))) => descriptor,
        Ok(Ok(None)) => {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::Badarg)
                .expect("invalid isatty descriptor leaves a terminal");
        }
        Ok(Err(rejection)) => {
            return call
                .raise(crate::arith::selected_projection_exception(rejection))
                .expect("rejected isatty projection leaves a terminal");
        }
        Err(rejection) => {
            return call
                .raise(crate::arith::selected_access_exception(rejection))
                .expect("rejected isatty argument leaves a terminal");
        }
    };
    let borrowed = match descriptor {
        0 => rustix::stdio::stdin(),
        1 => rustix::stdio::stdout(),
        _ => rustix::stdio::stderr(),
    };
    let name = match rustix::termios::tcgetattr(borrowed) {
        Ok(_) => "true",
        Err(rustix::io::Errno::NOTTY | rustix::io::Errno::INVAL) => "false",
        Err(_) => "ebadf",
    };
    match call.return_atom(args, erly_symbols::Atom::known(name)) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("a rejected isatty result leaves a terminal"),
    }
}
