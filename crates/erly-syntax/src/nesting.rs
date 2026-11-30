//! The nesting bound shared by the recursive term readers.

use std::cell::Cell;

/// Deepest node nesting the Erlang abstract-format and Core Erlang readers
/// accept.
///
/// [`erl_ast::parse_forms`](crate::erl_ast::parse_forms) and
/// [`core_erlang::from_term`](crate::core_erlang::from_term) descend one
/// Rust call per nested expression, type, or Core node, so an input nested
/// past this bound returns a typed nesting error instead of exhausting the
/// thread's stack. Every tree they return is at most this deep, which also
/// bounds the printers and destructors that walk it.
///
/// Compiler output stays far below the bound: no module in the OTP or
/// Elixir standard libraries nests its abstract code more than a few
/// hundred levels. A long list literal is the usual deep shape, because
/// each element adds one level. In an optimized build the abstract-format
/// reader, the hungrier of the two, reads about 1,400 levels within a
/// 2 MiB thread stack (Rust's default for spawned threads), so 1,000 levels
/// leaves headroom there. Unoptimized builds use several
/// times more stack per level and need a larger thread stack to reach the
/// bound.
pub const MAX_NESTING_DEPTH: usize = 1_000;

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// One level of reader recursion, released when dropped.
///
/// The count is per thread because the bound protects that thread's stack;
/// nested reader calls on one thread share it.
pub(crate) struct Nesting(());

impl Nesting {
    /// Enter one more level, or `None` past [`MAX_NESTING_DEPTH`].
    pub(crate) fn enter() -> Option<Self> {
        DEPTH.with(|depth| {
            let level = depth.get();
            if level >= MAX_NESTING_DEPTH {
                return None;
            }
            depth.set(level + 1);
            Some(Nesting(()))
        })
    }
}

impl Drop for Nesting {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}
