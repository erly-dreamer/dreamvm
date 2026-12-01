//! `erlang:match_spec_test/3`: lint and run an ETS or trace match specification
//! with [`dreamvm_core_heap::match_spec`], against the calling process.

use dreamvm_core_heap::match_spec::{self, Host, SeqToken};
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_word::{AtomTable, RawWord};

pub use dreamvm_core_heap::match_spec::TestError as MatchSpecTestError;

/// The calling process, as a match spec can see it.
pub struct ProcessView<'a> {
    pub self_pid: RawWord,
    /// Atom of this node's name.
    pub node_atom: u32,
    /// Atom of the name of the node in a slot of the node table.
    pub node_in_slot: &'a dyn Fn(u32) -> Option<u32>,
    pub seq_token: Option<SeqToken>,
    /// Where `{display, Term}` writes.
    pub display: &'a dyn Fn(&[u8]),
    /// Optional UTF-8 stack dump returned by `{process_dump}`.
    pub process_dump: Option<&'a [u8]>,
}

impl Host for ProcessView<'_> {
    fn self_pid(&self) -> RawWord {
        self.self_pid
    }

    fn node(&self) -> u32 {
        self.node_atom
    }

    fn remote_node(&self, slot: u32) -> Option<u32> {
        (self.node_in_slot)(slot)
    }

    fn seq_token(&self) -> Option<SeqToken> {
        self.seq_token.clone()
    }

    fn display(&self, text: &[u8]) {
        (self.display)(text);
    }

    fn process_dump(&self) -> Option<&[u8]> {
        self.process_dump
    }
}

/// `erlang:match_spec_test(Against, Spec, Type)`. The result is allocated in
/// `heap`; words returned by earlier heap reads stay valid.
///
/// # Errors
/// [`MatchSpecTestError`] for what the call raises.
pub fn match_spec_test(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    process: &ProcessView<'_>,
    against: RawWord,
    spec: RawWord,
    kind: RawWord,
) -> Result<RawWord, MatchSpecTestError> {
    match_spec::test(heap, atoms, process, against, spec, kind)
}
