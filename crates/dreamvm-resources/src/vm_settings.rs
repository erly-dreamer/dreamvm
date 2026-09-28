//! VM-owned scalar policies read by synchronous BIFs.
//!
//! These settings describe BEAM-visible behavior, not host resources. A VM
//! owns one [`VmSettings`] and installs it on its scheduler threads. The real
//! standard file descriptors and the global tracing subscriber remain
//! process-wide host services.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::vm_services::VmServices;
use dreamvm_term::OwnedTerm;

/// Encoding reported by `file:native_name_encoding/0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NativeNameEncoding {
    /// Latin-1 filenames.
    Latin1 = 1,
    /// UTF-8 filenames.
    Utf8 = 2,
}

/// Handling of filenames that cannot be decoded under the active encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FilenameWarningMode {
    /// Skip and optionally warn.
    Warning = 0,
    /// Skip without warning.
    Ignore = 1,
    /// Return a translation error.
    Error = 2,
}

/// Default encoding of the VM's standard I/O devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StdioEncoding {
    /// Latin-1 device encoding.
    Latin1 = 0,
    /// Unicode device encoding.
    Unicode = 1,
}

/// Character range used by printable-list rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PrintableRange {
    /// Latin-1 printable range.
    Latin1 = 0,
    /// Unicode printable range.
    Unicode = 1,
}

/// Mapping applied to legacy `error_logger` warning reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WarningMapMode {
    /// Preserve warning severity.
    Warning = 0,
    /// Map warnings to info.
    Info = 1,
    /// Map warnings to error.
    Error = 2,
}

/// Raw `kernel.error_logger_format_depth` state for one VM.
///
/// The value is retained rather than normalized because OTP distinguishes the
/// atom `unlimited`, integers, and every other term at read time. Compound
/// values retain one detached owner until the VM consumes the setting.
#[derive(Clone)]
pub enum ErrorLoggerFormatDepth {
    /// The application environment does not contain the key.
    Unset,
    /// A scalar depth installed by VM construction or a host setting.
    Integer(i64),
    /// The exact configured term, including `unlimited` or an invalid value.
    Value(OwnedTerm),
}

/// Scalar settings belonging to one VM.
pub struct VmSettings {
    native_name_encoding: AtomicU8,
    filename_warning_mode: AtomicU8,
    stdio_encoding: AtomicU8,
    printable_range: AtomicU8,
    warning_map: AtomicU8,
    format_depth: Mutex<ErrorLoggerFormatDepth>,
    /// Whether this VM was constructed with the `dream_extensions` capability.
    ///
    /// Default `false`, so a default VM matches the pinned OTP: every
    /// BEAM-visible surface that diverges from or exceeds OTP stays off. Set
    /// once at construction (never inferred from live state) and read on the
    /// cold BIF paths that expose an extension. It is the effect gate for the
    /// `dream_extensions` tag, the analogue of the `clock` tag that installs the
    /// virtual clock.
    dream_extensions: AtomicBool,
}

impl Default for VmSettings {
    fn default() -> Self {
        Self::new()
    }
}

impl VmSettings {
    /// Construct settings with OTP defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            // 0 means no filename override; the file BIF performs its locale
            // fallback when it observes `None`.
            native_name_encoding: AtomicU8::new(0),
            filename_warning_mode: AtomicU8::new(FilenameWarningMode::Warning as u8),
            stdio_encoding: AtomicU8::new(StdioEncoding::Latin1 as u8),
            printable_range: AtomicU8::new(PrintableRange::Latin1 as u8),
            warning_map: AtomicU8::new(WarningMapMode::Warning as u8),
            format_depth: Mutex::new(ErrorLoggerFormatDepth::Unset),
            // OTP-faithful default: DREAM extensions off (ADR 0037).
            dream_extensions: AtomicBool::new(false),
        }
    }

    /// Set or clear the filename encoding override.
    pub fn set_native_name_encoding(&self, encoding: Option<NativeNameEncoding>) {
        self.native_name_encoding
            .store(encoding.map_or(0, |value| value as u8), Ordering::Relaxed);
    }

    #[must_use]
    /// Return the filename encoding override, or `None` for locale detection.
    pub fn native_name_encoding(&self) -> Option<NativeNameEncoding> {
        match self.native_name_encoding.load(Ordering::Relaxed) {
            1 => Some(NativeNameEncoding::Latin1),
            2 => Some(NativeNameEncoding::Utf8),
            _ => None,
        }
    }

    /// Set the filename translation warning policy.
    pub fn set_filename_warning_mode(&self, mode: Option<FilenameWarningMode>) {
        self.filename_warning_mode.store(
            mode.unwrap_or(FilenameWarningMode::Warning) as u8,
            Ordering::Relaxed,
        );
    }

    #[must_use]
    /// Return the filename translation warning policy.
    pub fn filename_warning_mode(&self) -> FilenameWarningMode {
        match self.filename_warning_mode.load(Ordering::Relaxed) {
            1 => FilenameWarningMode::Ignore,
            2 => FilenameWarningMode::Error,
            _ => FilenameWarningMode::Warning,
        }
    }

    /// Set the standard I/O device encoding.
    pub fn set_stdio_encoding(&self, encoding: StdioEncoding) {
        self.stdio_encoding.store(encoding as u8, Ordering::Relaxed);
    }

    #[must_use]
    /// Return the standard I/O device encoding.
    pub fn stdio_encoding(&self) -> StdioEncoding {
        match self.stdio_encoding.load(Ordering::Relaxed) {
            1 => StdioEncoding::Unicode,
            _ => StdioEncoding::Latin1,
        }
    }

    /// Set the printable character range.
    pub fn set_printable_range(&self, range: PrintableRange) {
        self.printable_range.store(range as u8, Ordering::Relaxed);
    }

    #[must_use]
    /// Return the printable character range.
    pub fn printable_range(&self) -> PrintableRange {
        match self.printable_range.load(Ordering::Relaxed) {
            1 => PrintableRange::Unicode,
            _ => PrintableRange::Latin1,
        }
    }

    /// Set the legacy warning severity mapping.
    pub fn set_warning_map(&self, mode: WarningMapMode) {
        self.warning_map.store(mode as u8, Ordering::Relaxed);
    }

    #[must_use]
    /// Return the legacy warning severity mapping.
    pub fn warning_map(&self) -> WarningMapMode {
        match self.warning_map.load(Ordering::Relaxed) {
            1 => WarningMapMode::Info,
            2 => WarningMapMode::Error,
            _ => WarningMapMode::Warning,
        }
    }

    /// Set the configured error logger format depth.
    pub fn set_format_depth(&self, depth: Option<i64>) {
        *self
            .format_depth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = depth.map_or(
            ErrorLoggerFormatDepth::Unset,
            ErrorLoggerFormatDepth::Integer,
        );
    }

    /// Store an exact detached `error_logger_format_depth` value.
    pub fn set_format_depth_owned(&self, value: Option<OwnedTerm>) {
        *self
            .format_depth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            value.map_or(ErrorLoggerFormatDepth::Unset, ErrorLoggerFormatDepth::Value);
    }

    #[must_use]
    /// Return the exact configured format-depth state.
    pub fn format_depth(&self) -> ErrorLoggerFormatDepth {
        self.format_depth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Enable or disable the `dream_extensions` capability for this VM. Set
    /// once at VM construction; a default VM leaves it `false` so its
    /// observable behaviour on pure-BEAM input matches OTP.
    pub fn set_dream_extensions(&self, enabled: bool) {
        self.dream_extensions.store(enabled, Ordering::Relaxed);
    }

    #[must_use]
    /// Whether the `dream_extensions` capability is enabled on this VM. Read by
    /// the BIF paths that expose a BEAM-visible DREAM extension (for example the
    /// generic `aes_ofb` cipher alias) to gate it off by default.
    pub fn dream_extensions_enabled(&self) -> bool {
        self.dream_extensions.load(Ordering::Relaxed)
    }
}

struct CurrentVm {
    settings: Arc<VmSettings>,
    services: Arc<VmServices>,
    cacerts: Arc<crate::cacerts_cache::CaCertsCache>,
    os_monitor: Arc<crate::os_monitor::OsMonitorState>,
    io_accounting: Arc<crate::io_accounting::IoAccounting>,
}

thread_local! {
    static CURRENT: RefCell<Option<CurrentVm>> = const { RefCell::new(None) };
    static STANDALONE_OS_MONITOR: crate::os_monitor::OsMonitorState =
        crate::os_monitor::OsMonitorState::default();
    static STANDALONE_CACERTS: Arc<crate::cacerts_cache::CaCertsCache> =
        Arc::new(crate::cacerts_cache::CaCertsCache::default());
}

// Compatibility state for direct synchronous-BIF tests that do not construct
// a scheduler. Runtime composition never treats this as a VM ownership root.
static FALLBACK: OnceLock<Arc<VmSettings>> = OnceLock::new();

/// Install the context for the VM currently executing on this thread.
///
/// The context carries scalar settings, the logging bridge, the CA cache,
/// typed OS-monitor state, and socket-wire accounting.
#[doc(hidden)]
pub fn set_current(
    settings: Arc<VmSettings>,
    services: Arc<VmServices>,
    cacerts: Arc<crate::cacerts_cache::CaCertsCache>,
    os_monitor: Arc<crate::os_monitor::OsMonitorState>,
    io_accounting: Arc<crate::io_accounting::IoAccounting>,
) {
    CURRENT.with(|slot| {
        *slot.borrow_mut() = Some(CurrentVm {
            settings,
            services,
            cacerts,
            os_monitor,
            io_accounting,
        });
    });
}

/// Clear the current VM context at the scheduler boundary.
#[doc(hidden)]
pub fn clear_current() {
    CURRENT.with(|slot| *slot.borrow_mut() = None);
}

/// Return the current VM's scalar settings.
///
/// Direct tests that invoke scalar-setting BIFs without a scheduler share
/// compatibility state. Runtime boot and off-slot paths use explicit per-VM
/// handles; scheduler slots install their current VM before dispatch.
#[must_use]
pub fn current_or_fallback() -> Arc<VmSettings> {
    CURRENT
        .with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|current| Arc::clone(&current.settings))
        })
        .unwrap_or_else(fallback)
}

/// Borrow the current VM's scalar settings without cloning its `Arc`.
///
/// This is the synchronous BIF read path. `VmRegistries::set_current_vm` is the
/// sole production installer, keeping this lower-layer slot synchronized with
/// the BIF registry slot. Only scalar settings use the process-wide fallback;
/// it exists for direct standalone tests.
pub fn with_current_or_fallback<R>(f: impl FnOnce(&VmSettings) -> R) -> R {
    CURRENT.with(|slot| {
        let current = slot.borrow();
        match current.as_ref() {
            Some(current) => f(&current.settings),
            None => f(fallback_ref()),
        }
    })
}

/// Borrow the service set installed for the current VM.
///
/// Unlike scalar BIF compatibility reads, services have no process-global
/// fallback: an unscoped host thread does not belong to an arbitrary VM.
pub fn with_current_services<R>(f: impl FnOnce(Option<&VmServices>) -> R) -> R {
    CURRENT.with(|slot| {
        let current = slot.borrow();
        f(current.as_ref().map(|current| current.services.as_ref()))
    })
}

/// Borrow the CA certificate cache installed for the current VM.
///
/// Direct synchronous-BIF tests without a scheduler use a per-thread cache.
/// Production runtime state always comes from the installed VM context.
///
/// # Panics
///
/// Never panics. `f` is called from exactly one of the two mutually
/// exclusive branches below (installed VM vs. standalone fallback), so each
/// `.expect()` on `f.take()` observes `Some` the one time it runs.
pub fn with_current_cacerts<R>(f: impl FnOnce(&crate::cacerts_cache::CaCertsCache) -> R) -> R {
    let mut f = Some(f);
    let current_result = CURRENT.with(|slot| {
        let current = slot.borrow();
        current
            .as_ref()
            .map(|current| f.take().expect("CA-cache callback consumed once")(&current.cacerts))
    });
    match current_result {
        Some(result) => result,
        None => STANDALONE_CACERTS.with(|cache| {
            f.take()
                .expect("CA-cache callback available for standalone call")(cache)
        }),
    }
}

/// Capture the exact CA cache installed for the current VM.
///
/// Direct BIF tests without a scheduler receive their exact per-thread cache.
/// Selected trap producers call this before worker admission and carry the
/// returned `Arc`; worker and resume paths never rediscover ambient VM state.
#[doc(hidden)]
#[must_use]
pub fn current_or_standalone_cacerts() -> Arc<crate::cacerts_cache::CaCertsCache> {
    CURRENT
        .with(|slot| {
            slot.borrow()
                .as_ref()
                .map(|current| Arc::clone(&current.cacerts))
        })
        .unwrap_or_else(|| STANDALONE_CACERTS.with(Arc::clone))
}

/// Borrow the OS-monitor state installed for the current VM.
///
/// Direct unit tests without a scheduler use a typed per-thread fallback.
///
/// # Panics
///
/// Never panics. `f` is called from exactly one of the two mutually
/// exclusive branches below (installed VM vs. standalone fallback), so each
/// `.expect()` on `f.take()` observes `Some` the one time it runs.
pub fn with_current_os_monitor<R>(f: impl FnOnce(&crate::os_monitor::OsMonitorState) -> R) -> R {
    let mut f = Some(f);
    let current_result = CURRENT.with(|slot| {
        let current = slot.borrow();
        current.as_ref().map(|current| {
            f.take().expect("OS-monitor callback consumed once")(&current.os_monitor)
        })
    });
    match current_result {
        Some(result) => result,
        None => STANDALONE_OS_MONITOR.with(|state| {
            f.take()
                .expect("OS-monitor callback available for standalone call")(state)
        }),
    }
}

/// Clone the socket-I/O accounting handle installed for the current VM.
#[doc(hidden)]
#[must_use]
pub fn current_io_accounting() -> Option<Arc<crate::io_accounting::IoAccounting>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|current| Arc::clone(&current.io_accounting))
    })
}

/// Return the installed settings handle, if any.
#[doc(hidden)]
#[must_use]
pub fn current() -> Option<Arc<VmSettings>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|current| Arc::clone(&current.settings))
    })
}

/// Return the installed service set, if any.
#[doc(hidden)]
#[must_use]
pub fn current_services() -> Option<Arc<VmServices>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|current| Arc::clone(&current.services))
    })
}

/// Return the installed CA certificate cache, if any.
#[doc(hidden)]
#[must_use]
pub fn current_cacerts() -> Option<Arc<crate::cacerts_cache::CaCertsCache>> {
    CURRENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|current| Arc::clone(&current.cacerts))
    })
}

fn fallback() -> Arc<VmSettings> {
    Arc::clone(FALLBACK.get_or_init(|| Arc::new(VmSettings::new())))
}

fn fallback_ref() -> &'static VmSettings {
    FALLBACK
        .get_or_init(|| Arc::new(VmSettings::new()))
        .as_ref()
}

// -- Mutex poisoning --------------------------------------------------------
//
// A contained panic (BIF, native process, fiber) can land while a scheduler
// holds one of this module's locks. `resilience.md` ("Mutex poisoning")
// requires a later acquisition to recover rather than re-raise: these critical
// sections are plain container operations, so the guarded value still
// satisfies its own invariants. Resolving the poison with `unwrap` would
// re-raise the contained panic on whatever thread arrived next, often outside
// any `catch_unwind`.

#[cfg(test)]
mod poisoning_tests {
    use super::*;

    #[test]
    fn poisoned_format_depth_lock_still_reads_and_writes() {
        let settings = std::sync::Arc::new(VmSettings::new());
        settings.set_format_depth(Some(30));

        let owner = std::sync::Arc::clone(&settings);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.format_depth.lock().expect("format-depth lock");
                panic!("poison the format-depth lock");
            })
            .join()
            .is_err()
        );

        assert!(matches!(
            settings.format_depth(),
            ErrorLoggerFormatDepth::Integer(30)
        ));
        settings.set_format_depth(None);
        assert!(matches!(
            settings.format_depth(),
            ErrorLoggerFormatDepth::Unset
        ));
    }
}
