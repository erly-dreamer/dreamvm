//! Private safe-heap authority for the temporary term-family migration.

use std::cell::Cell;

/// Proof that one [`crate::ProcessHeap`] owns the temporary migration kernel.
///
/// The token is zero-sized, non-`Clone`, and private to this crate. It does not
/// allocate an attachment table or add storage to each process. A later family
/// bridge borrows it mutably so tracing and rewrite authority cannot be lent by
/// two safe paths at once.
pub(crate) struct MigrationHeapAuthority {
    _exclusive: Cell<()>,
}

impl MigrationHeapAuthority {
    pub(crate) const fn new() -> Self {
        Self {
            _exclusive: Cell::new(()),
        }
    }
}

const _: () = assert!(std::mem::size_of::<MigrationHeapAuthority>() == 0);

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;

    #[test]
    fn authority_does_not_expand_the_safe_heap_record() {
        assert_eq!(std::mem::size_of::<MigrationHeapAuthority>(), 0);
        assert_eq!(
            std::mem::size_of::<crate::ProcessHeap>(),
            72,
            "the migration authority must not expand the safe ProcessHeap baseline"
        );
    }
}
