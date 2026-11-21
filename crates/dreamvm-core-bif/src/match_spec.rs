//! `erlang:match_spec_test/3`: lint and run an ETS or trace match specification
//! with [`dreamvm_core_heap::match_spec`], against the calling process.

use std::cmp::Ordering;
use std::rc::Rc;

use dreamvm_core_heap::compare::beam_cmp_in_heap_with_atom_table;
use dreamvm_core_heap::match_spec::codec::{Codec, CodecError};
use dreamvm_core_heap::match_spec::eval::{
    Host, Outcome, RunError, SeqToken, run_table, run_trace,
};
use dreamvm_core_heap::match_spec::lint::{Dialect, lint};
use dreamvm_core_heap::match_spec::term::{Opaque, OpaqueKind, OpaqueOrder, Term};
use dreamvm_core_heap::region::HeapMut;
use dreamvm_core_word::{AtomTable, RawWord, TAG_CONS};

/// What a failed `match_spec_test/3` call raises.
#[derive(Debug, PartialEq, Eq)]
pub enum MatchSpecTestError {
    /// `error:badarg`.
    BadArg,
    /// `error:system_limit`.
    SystemLimit,
    /// `error:notsup`: the spec does something DREAM cannot do here.
    Unsupported(&'static str),
}

impl From<CodecError> for MatchSpecTestError {
    fn from(error: CodecError) -> Self {
        match error {
            CodecError::BadArg => Self::BadArg,
            CodecError::SystemLimit => Self::SystemLimit,
        }
    }
}

/// The calling process, as a match spec can see it.
pub struct ProcessView<'a> {
    pub self_pid: RawWord,
    /// Atom of this node's name.
    pub node_atom: u32,
    /// Atom of the node a pid, port or reference that is not local belongs to.
    pub remote_node_of: &'a dyn Fn(&HeapMut<'_>, RawWord) -> Option<u32>,
    pub seq_token: Option<SeqTokenView>,
    /// Where `{display, Term}` writes.
    pub display: &'a dyn Fn(&[u8]),
}

/// The calling process's sequential trace token.
pub struct SeqTokenView {
    pub label: RawWord,
    pub last_count: i64,
    pub serial: i64,
    /// Names of the flags that are on.
    pub flags: Vec<&'static str>,
}

/// `erlang:match_spec_test(Against, Spec, Type)`. The result is allocated in
/// `heap`; words returned by earlier heap reads stay valid.
pub fn match_spec_test(
    heap: &mut HeapMut<'_>,
    atoms: &AtomTable,
    process: &ProcessView<'_>,
    against: RawWord,
    spec: RawWord,
    kind: RawWord,
) -> Result<RawWord, MatchSpecTestError> {
    let dialect = match kind.as_atom().and_then(|a| atoms.resolve(a)).as_deref() {
        Some("trace") => Dialect::Trace,
        Some("table") => Dialect::Table,
        _ => return Err(MatchSpecTestError::BadArg),
    };
    let mut codec = Codec::new(atoms);
    let arguments = if dialect == Dialect::Trace {
        // `against` is a list; whatever ends an improper one is ignored.
        let mut args = Vec::new();
        let mut cur = against;
        if !cur.is_nil() && heap.object_tail(cur, TAG_CONS).is_none() {
            return Err(MatchSpecTestError::BadArg);
        }
        while let Some(cell) = heap.object_tail(cur, TAG_CONS) {
            let (head, tail) = (cell[0], cell[1]);
            args.push(codec.decode(heap, head, 0)?);
            cur = tail;
        }
        Some(args)
    } else {
        None
    };
    let spec_term = codec.decode(heap, spec, 0)?;
    let object = match arguments {
        None => Some(codec.decode(heap, against, 0)?),
        Some(_) => None,
    };

    let result = match lint(&spec_term, dialect) {
        Err(diagnostics) => {
            let list: Vec<Term> = diagnostics
                .into_iter()
                .map(|text| {
                    Term::Tuple(vec![
                        Term::atom("error"),
                        Term::proper_list(
                            text.into_iter()
                                .map(|b| Term::small(i64::from(b)))
                                .collect(),
                        ),
                    ])
                })
                .collect();
            Term::Tuple(vec![Term::atom("error"), Term::proper_list(list)])
        }
        Ok(program) => {
            let mut host = ProcessHost::new(heap, atoms, process, &mut codec);
            let outcome = match (&arguments, &object) {
                (Some(args), _) => run_trace(&program, args, &mut host),
                (None, Some(object)) => run_table(&program, object, &mut host),
                (None, None) => unreachable!("one of the two is always decoded"),
            }
            .map_err(|RunError::Unsupported(what)| MatchSpecTestError::Unsupported(what))?;
            ok_tuple(outcome)
        }
    };
    Ok(codec.encode(heap, &result)?)
}

/// `{ok, Result, Flags, Warnings}`; OTP 29 raises no warnings.
fn ok_tuple(outcome: Outcome) -> Term {
    let mut flags = Vec::new();
    if outcome.return_trace {
        flags.push(Term::atom("return_trace"));
    }
    if outcome.exception_trace {
        flags.push(Term::atom("exception_trace"));
    }
    Term::Tuple(vec![
        Term::atom("ok"),
        outcome.value,
        Term::proper_list(flags),
        Term::Nil,
    ])
}

// ----------------------------------------------------------------------------
// The host a spec runs against
// ----------------------------------------------------------------------------

struct ProcessHost<'h, 'a, 'b> {
    heap: &'h HeapMut<'b>,
    atoms: &'a AtomTable,
    process: &'a ProcessView<'a>,
    self_pid: Term,
    seq_token: Option<SeqToken>,
}

impl<'h, 'a, 'b> ProcessHost<'h, 'a, 'b> {
    fn new(
        heap: &'h HeapMut<'b>,
        atoms: &'a AtomTable,
        process: &'a ProcessView<'a>,
        codec: &mut Codec<'_>,
    ) -> Self {
        let self_pid = codec.opaque(heap, process.self_pid);
        let seq_token = process.seq_token.as_ref().map(|t| SeqToken {
            label: codec.decode(heap, t.label, 0).unwrap_or(Term::Nil),
            last_count: Term::small(t.last_count),
            serial: Term::small(t.serial),
            flags: t.flags.clone(),
        });
        Self {
            heap,
            atoms,
            process,
            self_pid,
            seq_token,
        }
    }
}

impl OpaqueOrder for ProcessHost<'_, '_, '_> {
    fn compare(&self, a: &Opaque, b: &Opaque, exact: bool) -> Ordering {
        beam_cmp_in_heap_with_atom_table(self.heap, Some(self.atoms), a.raw, b.raw, exact)
    }
}

impl Host for ProcessHost<'_, '_, '_> {
    fn self_pid(&self) -> Term {
        self.self_pid.clone()
    }

    fn node_name(&self) -> Rc<str> {
        self.atoms
            .resolve(self.process.node_atom)
            .map_or_else(|| Rc::from("nonode@nohost"), |n| Rc::from(n.as_str()))
    }

    fn node_of(&self, o: &Opaque) -> Option<Rc<str>> {
        let atom = match o.kind {
            OpaqueKind::Pid | OpaqueKind::Port | OpaqueKind::Ref => {
                (self.process.remote_node_of)(self.heap, o.raw).unwrap_or(self.process.node_atom)
            }
            _ => return None,
        };
        self.atoms.resolve(atom).map(|n| Rc::from(n.as_str()))
    }

    fn seq_token(&self) -> Option<SeqToken> {
        self.seq_token.clone()
    }

    fn display(&mut self, text: &[u8]) {
        (self.process.display)(text);
    }
}
