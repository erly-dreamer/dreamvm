//! The bounds shared by the recursive term readers.

use std::cell::Cell;

/// Thread stack size the term readers need at their bounds: 8 MiB, the
/// usual main-thread stack.
///
/// The Erlang abstract-format and Core Erlang readers recurse once per
/// nested node, and so do the printers, rewrite passes, `Clone`, and
/// `Drop` for the trees they return. Within [`MAX_NESTING_DEPTH`] and
/// [`MAX_LIST_LENGTH`], all of that fits in this much stack in an optimized
/// build. Rust's default for a spawned thread is 2 MiB, so code that reads
/// untrusted modules off the main thread should spawn its thread with
/// `std::thread::Builder::stack_size(READER_STACK_SIZE)`. Unoptimized builds
/// use several times more stack per level.
pub const READER_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Deepest node nesting the Erlang abstract-format and Core Erlang readers
/// accept.
///
/// [`erl_ast::parse_forms`](crate::erl_ast::parse_forms) and
/// [`core_erlang::from_term`](crate::core_erlang::from_term) descend one
/// Rust call per nested expression, type, or Core node, and an input nested
/// past this bound returns a typed nesting error instead of exhausting the
/// thread's stack. A list's length does not count: its elements are read in
/// a loop and bounded by [`MAX_LIST_LENGTH`].
///
/// Compiler output stays far below the bound: no module in the OTP 29 or
/// Elixir 1.20 standard libraries nests its abstract code more than 265
/// levels. The bound is set by the stack the deepest shapes need. This
/// table gives the deepest input of each shape that parses, prints, runs a
/// rewrite pass, clones, and drops on one [`READER_STACK_SIZE`] thread in a
/// release build; the rewrite pass is the hungriest step.
///
/// | Nested shape                 | Levels |
/// |------------------------------|-------:|
/// | map expression               |  1,111 |
/// | `case`                       |  1,199 |
/// | `fun`                        |  1,209 |
/// | record expression            |  1,229 |
/// | binary segment               |  1,307 |
/// | `try`, tuple, comprehension  |  1,434 |
/// | match, operator, list        |  1,678 |
/// | record type                  |  2,040 |
/// | map type                     |  2,098 |
///
/// Core Erlang nodes need less stack than any of these.
pub const MAX_NESTING_DEPTH: usize = 1_000;

/// Longest list expression or pattern the Erlang abstract-format reader
/// accepts.
///
/// The reader, printer, and rewrite passes walk a list's elements in a
/// loop, but the derived `Clone` and `PartialEq` recurse once per element:
/// a list of about 9,600 elements is the longest that clones within one
/// [`READER_STACK_SIZE`] thread in a release build. Generated tables are
/// the long lists in practice; no list in the OTP 29 or Elixir 1.20
/// standard libraries has more than a few hundred elements. A Core Erlang
/// list that is not a literal is a chain of `c_cons` nodes and counts
/// against [`MAX_NESTING_DEPTH`] instead.
pub const MAX_LIST_LENGTH: usize = 5_000;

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
