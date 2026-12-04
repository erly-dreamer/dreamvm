//! The armed line breakpoints of `erl_debugger:breakpoint/3`.
//!
//! OTP arms a debugger line breakpoint on each instrumented `debug_line` of the
//! line (`beam_bp.c` patches `i_disabled_line_breakpoint`), not on a function or
//! a trace session, so this table sits beside the function breakpoints rather
//! than in them. It is forgotten with a module's other breakpoints when the
//! module is reloaded or deleted. OTP's breakpoints belong to one code instance,
//! so old code still running after a reload keeps its own; here a reload clears
//! the module's lines for old and new code alike.

use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::HashSet;
use std::sync::RwLock;

/// Armed `(module, line)` breakpoints.
#[derive(Default)]
pub(crate) struct LineBreakpoints {
    armed: RwLock<HashSet<(u32, u32)>>,
    /// Whether any line breakpoint is armed: the interpreter's fast check.
    any: AtomicBool,
}

impl LineBreakpoints {
    pub(crate) fn has_any(&self) -> bool {
        self.any.load(Ordering::Acquire)
    }

    pub(crate) fn set(&self, module: u32, line: u32, on: bool) {
        let mut armed = self.armed.write().unwrap_or_else(|e| e.into_inner());
        if on {
            armed.insert((module, line));
        } else {
            armed.remove(&(module, line));
        }
        self.any.store(!armed.is_empty(), Ordering::Release);
    }

    pub(crate) fn is_armed(&self, module: u32, line: u32) -> bool {
        self.has_any()
            && self
                .armed
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&(module, line))
    }

    /// Whether any line of `module` is armed, without collecting the lines.
    pub(crate) fn any_for_module(&self, module: u32) -> bool {
        self.has_any()
            && self
                .armed
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|&(m, _)| m == module)
    }

    pub(crate) fn forget(&self, module: u32) {
        let mut armed = self.armed.write().unwrap_or_else(|e| e.into_inner());
        armed.retain(|&(m, _)| m != module);
        self.any.store(!armed.is_empty(), Ordering::Release);
    }

    pub(crate) fn lines_of(&self, module: u32) -> Vec<u32> {
        if !self.has_any() {
            return Vec::new();
        }
        let mut out: Vec<u32> = self
            .armed
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|&(m, line)| (m == module).then_some(line))
            .collect();
        out.sort_unstable();
        out
    }
}
