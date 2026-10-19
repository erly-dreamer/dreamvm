//! Rooted ERTS `%T` rendering for diagnostic byte sinks.
//!
//! Precision is the shared signed counter in OTP's `erl_printf_term.c`, not
//! a character cap or a nesting depth. Control punctuation consumes no units.

use std::borrow::Cow;

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingEtfAdmission, YieldingEtfIdentity, YieldingListCell, YieldingMapSnapshotDirection,
    YieldingMapSnapshotId, YieldingMapSnapshotRole, YieldingMapSnapshotStep, YieldingResumeContext,
    YieldingResumeFailure, YieldingRootId, YieldingRootSeed, YieldingSemanticPurpose,
    YieldingSemanticResult, YieldingSemanticStep,
};
use dreamvm_term::{FunKind, LexicalTermClass, OwnedTermNativeRecordHeader, RegionSetNumber};
use erly_symbols::Atom;

const WORK_PER_SLICE: usize = 32;
const RESULT_BYTES_PER_SLICE: usize = 128;

/// OTP's `vadd_dmc_err` formats into `DMC_ERR_STR_LEN` bytes, including the
/// trailing NUL. Diagnostic strings are BEAM lists of the retained bytes, so
/// a full buffer may end inside a UTF-8 sequence.
const MATCH_SPEC_DIAGNOSTIC_BYTES: usize = 99;

/// Why a diagnostic byte prefix or template cannot be retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MatchSpecDiagnosticError {
    /// The supplied prefix exceeds the pinned C-buffer payload width.
    #[error("diagnostic prefix exceeds the pinned payload width")]
    PrefixTooLong,
    /// Template placeholders and supplied arguments do not match exactly.
    #[error("diagnostic template arguments do not match its placeholders")]
    ArgumentMismatch,
}

/// One exact C-buffer-width diagnostic, ready for a destination-owned byte
/// charlist build. The payload intentionally has no UTF-8 invariant.
#[derive(Clone)]
pub struct MatchSpecDiagnosticBytes {
    bytes: [u8; MATCH_SPEC_DIAGNOSTIC_BYTES],
    len: usize,
}

impl MatchSpecDiagnosticBytes {
    /// Retain only the exact canonical printer prefix accepted by the C buffer.
    ///
    /// # Errors
    /// Rejects a byte sequence longer than the pinned 99-byte payload.
    pub fn from_prefix(bytes: &[u8]) -> Result<Self, MatchSpecDiagnosticError> {
        if bytes.len() > MATCH_SPEC_DIAGNOSTIC_BYTES {
            return Err(MatchSpecDiagnosticError::PrefixTooLong);
        }
        let mut result = Self {
            bytes: [0; MATCH_SPEC_DIAGNOSTIC_BYTES],
            len: bytes.len(),
        };
        result.bytes[..bytes.len()].copy_from_slice(bytes);
        Ok(result)
    }

    /// Borrow the exact printed prefix without a UTF-8 conversion.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    fn push(&mut self, byte: u8) {
        if self.len < self.bytes.len() {
            self.bytes[self.len] = byte;
            self.len += 1;
        }
    }

    fn extend(&mut self, bytes: &[u8]) {
        for &byte in bytes.iter().take(self.bytes.len().saturating_sub(self.len)) {
            self.push(byte);
        }
    }
}

/// Substitute OTP's `%T` and `%d` diagnostic arguments after the existing
/// rooted `%T` printer has produced its byte charlist. This mirrors the
/// final `erts_vsnprintf` buffer rather than converting it through UTF-8.
///
/// # Errors
/// Rejects a template whose arguments do not match its placeholders.
pub fn format_match_spec_diagnostic_bytes(
    template: &str,
    term: Option<&[u8]>,
    number: Option<u32>,
) -> Result<MatchSpecDiagnosticBytes, MatchSpecDiagnosticError> {
    let mut out = MatchSpecDiagnosticBytes {
        bytes: [0; MATCH_SPEC_DIAGNOSTIC_BYTES],
        len: 0,
    };
    let mut used_term = false;
    let mut used_number = false;
    let mut source = template.as_bytes().iter().copied();
    while let Some(byte) = source.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        match source.next() {
            Some(b'%') => out.push(b'%'),
            Some(b'T') if !used_term => {
                out.extend(term.ok_or(MatchSpecDiagnosticError::ArgumentMismatch)?);
                used_term = true;
            }
            Some(b'd') if !used_number => {
                let value = number.ok_or(MatchSpecDiagnosticError::ArgumentMismatch)? as i32;
                if value < 0 {
                    out.push(b'-');
                }
                let mut digits = [0_u8; 10];
                let mut len = 0;
                let mut magnitude = value.unsigned_abs();
                loop {
                    digits[len] = b'0' + (magnitude % 10) as u8;
                    len += 1;
                    magnitude /= 10;
                    if magnitude == 0 {
                        break;
                    }
                }
                while len != 0 {
                    len -= 1;
                    out.push(digits[len]);
                }
                used_number = true;
            }
            _ => return Err(MatchSpecDiagnosticError::ArgumentMismatch),
        }
    }
    if used_term != term.is_some() || used_number != number.is_some() {
        return Err(MatchSpecDiagnosticError::ArgumentMismatch);
    }
    Ok(out)
}

pub(crate) fn start(precision: i64) -> YieldingBifStart {
    YieldingBifStart::new(PrinterSeed {
        precision,
        destination: PrinterDestination::ByteCharlist,
    })
}

/// Render only the C diagnostic buffer's first 99 bytes, with the same
/// rooted term traversal and no second term formatter.
pub fn selected_match_spec_diagnostic_start() -> YieldingBifStart {
    YieldingBifStart::new(PrinterSeed {
        precision: i64::from(i32::MAX),
        destination: PrinterDestination::MatchSpecDiagnostic,
    })
}

pub(crate) fn display(runtime: Option<tokio::runtime::Handle>) -> YieldingBifStart {
    YieldingBifStart::new(PrinterSeed {
        precision: i64::from(i32::MAX),
        destination: PrinterDestination::Stdout { runtime },
    })
}

enum PrinterDestination {
    ByteCharlist,
    MatchSpecDiagnostic,
    Stdout {
        runtime: Option<tokio::runtime::Handle>,
    },
}

struct PrinterSeed {
    precision: i64,
    destination: PrinterDestination,
}

impl YieldingBifSeed for PrinterSeed {
    fn root_seed_count(&self) -> usize {
        2
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source, accumulator] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Printer {
            precision: self.precision,
            active: Some(Work::term(*source)),
            stack: Vec::new(),
            bytes: Vec::new(),
            done: false,
            suffix_added: false,
            remaining: None,
            accumulator: *accumulator,
            system_limit: false,
            slice_reductions: 0,
            destination: self.destination,
        }))
    }
}

enum Work {
    Term {
        root: YieldingRootId,
        entered: bool,
    },
    Tuple {
        root: YieldingRootId,
        next: usize,
        arity: usize,
    },
    ListCheck {
        source: YieldingRootId,
        cursor: Option<YieldingRootId>,
        head: Option<YieldingRootId>,
    },
    List {
        cursor: YieldingRootId,
        head: Option<YieldingRootId>,
        quoted: bool,
        first: bool,
    },
    BinaryCheck {
        root: YieldingRootId,
        offset: u64,
        len: u64,
    },
    Binary {
        root: YieldingRootId,
        offset: u64,
        len: u64,
        quoted: bool,
    },
    Record {
        root: YieldingRootId,
        header: OwnedTermNativeRecordHeader,
        order: Vec<(u32, usize)>,
        next: usize,
        stage: u8,
    },
    Atom(Atom),
    Punctuation(&'static [u8]),
    Map(MapWork),
    MapSequence {
        cursor: YieldingRootId,
        head: Option<YieldingRootId>,
        first: bool,
    },
    Association {
        root: YieldingRootId,
        stage: u8,
    },
}

enum MapPhase {
    Snapshot,
    Collect,
    Sort,
    Emit,
}

struct MapAssociation {
    pair: YieldingRootId,
    key: YieldingRootId,
}

// Small-map sorting retains only observations of the existing owner's roots.
// Large maps preserve the sole Store's VM-local physical traversal.
struct MapWork {
    source: Option<YieldingRootId>,
    snapshot: Option<YieldingMapSnapshotId>,
    cursor: Option<YieldingRootId>,
    expected: usize,
    phase: MapPhase,
    pairs: Vec<MapAssociation>,
    pending_pair: Option<YieldingRootId>,
    pending_key: Option<YieldingRootId>,
    outer: usize,
    inner: usize,
    next: usize,
}

impl Work {
    fn term(root: YieldingRootId) -> Self {
        Self::Term {
            root,
            entered: false,
        }
    }
}

struct Printer {
    precision: i64,
    active: Option<Work>,
    stack: Vec<Work>,
    bytes: Vec<u8>,
    done: bool,
    suffix_added: bool,
    remaining: Option<usize>,
    accumulator: YieldingRootId,
    system_limit: bool,
    slice_reductions: u32,
    destination: PrinterDestination,
}

impl Printer {
    fn append(&mut self, bytes: &[u8]) -> Result<(), YieldingResumeFailure> {
        let bytes = if matches!(self.destination, PrinterDestination::MatchSpecDiagnostic) {
            &bytes[..bytes
                .len()
                .min(MATCH_SPEC_DIAGNOSTIC_BYTES.saturating_sub(self.bytes.len()))]
        } else {
            bytes
        };
        self.bytes
            .try_reserve(bytes.len())
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        self.bytes.extend_from_slice(bytes);
        if matches!(self.destination, PrinterDestination::MatchSpecDiagnostic)
            && self.bytes.len() == MATCH_SPEC_DIAGNOSTIC_BYTES
        {
            self.done = true;
        }
        Ok(())
    }

    fn reserve_stack(&mut self, count: usize) -> Result<(), YieldingResumeFailure> {
        self.stack
            .try_reserve(count + 1)
            .map_err(|_| YieldingResumeFailure::Allocation)
    }

    fn enter(&mut self) -> bool {
        let previous = self.precision;
        self.precision -= 1;
        if previous <= 0 {
            self.done = true;
            false
        } else {
            true
        }
    }

    fn atom(&mut self, atom: &Atom) -> Result<(), YieldingResumeFailure> {
        self.append(&atom_bytes(atom))?;
        self.precision -= atom.as_str().len() as i64;
        if self.precision <= 0 {
            self.done = true;
        }
        Ok(())
    }

    fn channel(
        context: &mut YieldingResumeContext<'_>,
        node: &Atom,
    ) -> Result<Option<u32>, YieldingResumeFailure> {
        let domain = context.etf_identity_domain()?;
        if domain.wire_identity().atom() == node {
            return Ok(Some(0));
        }
        if !context.resolve_etf_atom(node, YieldingEtfAdmission::Admit)? {
            return Ok(None);
        }
        Ok(dreamvm_term::atom_registry::try_intern_atom(node)
            .ok()
            .map(|atom| atom.index()))
    }

    fn identity(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        let identity = context
            .etf_identity(root)?
            .ok_or(YieldingResumeFailure::Projection)?;
        let text = match identity {
            YieldingEtfIdentity::Reference(reference) => reference_bytes(context, &reference)?,
            YieldingEtfIdentity::MagicReference { reference, payload } => {
                // OTP saves the existing MagicRef association before printing.
                if !context.save_etf_magic_reference(&reference, &payload)? {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
                reference_bytes(context, &reference)?
            }
            YieldingEtfIdentity::Pid(pid) => Self::channel(context, &pid.node_atom())?
                .map(|channel| format_pid_identity(channel, &pid)),
            YieldingEtfIdentity::Port(port) => Self::channel(context, &port.node_atom())?
                .map(|channel| format_port_identity(channel, &port)),
        };
        if let Some(text) = text {
            self.append(&text)
        } else {
            self.system_limit = true;
            self.done = true;
            Ok(())
        }
    }

    // Each successful step either finishes its active work or stores every
    // new root in that work/stack. A rejected step restores the active work,
    // including an already popped list head, before returning to the scheduler.
    fn step(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut Work,
    ) -> Result<bool, YieldingResumeFailure> {
        match work {
            Work::Term { root, entered } => {
                if !*entered {
                    if !self.enter() {
                        return Ok(true);
                    }
                    *entered = true;
                }
                let root = *root;
                match context.etf_term_class(root)? {
                    LexicalTermClass::Integer | LexicalTermClass::Float => {
                        let text = match context
                            .number(root)?
                            .ok_or(YieldingResumeFailure::Projection)?
                        {
                            RegionSetNumber::Small(value) => value.to_string(),
                            RegionSetNumber::BigInt(value) => value.to_string(),
                            RegionSetNumber::Float(value) => {
                                dreamvm_term::format_float_scientific(value, 6)
                            }
                        };
                        self.append(text.as_bytes())?;
                    }
                    LexicalTermClass::Atom => {
                        let atom = context
                            .atom_identity(root)?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        self.atom(&atom)?;
                    }
                    LexicalTermClass::Nil => self.append(b"[]")?,
                    LexicalTermClass::Reference
                    | LexicalTermClass::Port
                    | LexicalTermClass::Pid => {
                        self.identity(context, root)?;
                    }
                    LexicalTermClass::Function => {
                        let fun = context
                            .etf_fun_header(root)?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        if fun.kind == FunKind::Local {
                            self.append(
                                format!(
                                    "#Fun<{}.{}.{}>",
                                    fun.module.as_str(),
                                    fun.old_index,
                                    fun.old_uniq as i32
                                )
                                .as_bytes(),
                            )?;
                        } else {
                            let mut text = b"fun ".to_vec();
                            text.extend_from_slice(&atom_bytes(&fun.module));
                            text.push(b':');
                            text.extend_from_slice(&atom_bytes(&fun.function));
                            text.extend_from_slice(format!("/{}", fun.arity).as_bytes());
                            self.append(&text)?;
                            // Unlike PRINT_ATOM, external fun names cannot
                            // stop the printer between the module and function.
                            self.precision -=
                                (fun.module.as_str().len() + fun.function.as_str().len()) as i64;
                        }
                    }
                    LexicalTermClass::Resource => {
                        let resource = context
                            .resource_ref(root)?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        // Native DREAM resources are an additive term shape.
                        // NIF resources are MagicRefs and use the Ref arm.
                        self.append(format!("#Resource<{}>", resource.type_name()).as_bytes())?;
                    }
                    LexicalTermClass::Tuple { arity } => {
                        self.append(b"{")?;
                        *work = Work::Tuple {
                            root,
                            next: 0,
                            arity,
                        };
                        return Ok(false);
                    }
                    LexicalTermClass::ListCell => {
                        *work = Work::ListCheck {
                            source: root,
                            cursor: None,
                            head: None,
                        };
                        return Ok(false);
                    }
                    LexicalTermClass::Binary { bit_len } => {
                        if bit_len == 0 || bit_len % 8 != 0 {
                            self.append(b"<<")?;
                            *work = Work::Binary {
                                root,
                                offset: 0,
                                len: bit_len,
                                quoted: false,
                            };
                        } else {
                            *work = Work::BinaryCheck {
                                root,
                                offset: 0,
                                len: bit_len,
                            };
                        }
                        return Ok(false);
                    }
                    LexicalTermClass::NativeRecord { .. } => {
                        let header = context
                            .etf_native_record_header(root)?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        // OTP definitions store keys and values in atom-index
                        // order; the public header exposes definition order.
                        let mut indexed = Vec::new();
                        indexed
                            .try_reserve_exact(header.field_names.len())
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        for (ordinal, field) in header.field_names.iter().enumerate() {
                            let index = dreamvm_term::atom_registry::try_intern_atom(field)
                                .map_err(|_| YieldingResumeFailure::Allocation)?
                                .index();
                            indexed.push((index, ordinal));
                        }
                        // Keep occurrence identity through the existing key sort.
                        // Equal names retain definition order on the pinned build.
                        indexed.sort_unstable();
                        self.append(b"#")?;
                        *work = Work::Record {
                            root,
                            header,
                            order: indexed,
                            next: 0,
                            stage: 0,
                        };
                        return Ok(false);
                    }
                    LexicalTermClass::Map { pairs } => {
                        self.append(b"#{")?;
                        *work = Work::Map(MapWork {
                            source: Some(root),
                            snapshot: None,
                            cursor: None,
                            expected: pairs,
                            phase: MapPhase::Snapshot,
                            pairs: Vec::new(),
                            pending_pair: None,
                            pending_key: None,
                            outer: 1,
                            inner: 1,
                            next: 0,
                        });
                        return Ok(false);
                    }
                }
                context.release_root(root)?;
                Ok(true)
            }
            Work::Tuple { root, next, arity } => {
                if *next == *arity {
                    self.append(b"}")?;
                    context.release_root(*root)?;
                    return Ok(true);
                }
                self.reserve_stack(1)?;
                self.bytes
                    .try_reserve(1)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let child = context.retain_tuple_element(*root, *next)?;
                if *next != 0 {
                    self.bytes.push(b',');
                }
                *next += 1;
                self.stack.push(Work::term(child));
                Ok(false)
            }
            Work::ListCheck {
                source,
                cursor,
                head,
            } => {
                let scan = match *cursor {
                    Some(cursor) => cursor,
                    None => {
                        let retained = context.retain_root(*source)?;
                        *cursor = Some(retained);
                        retained
                    }
                };
                if head.is_none() {
                    match context.pop_list_root(scan)? {
                        YieldingListCell::Cons { head: retained } => *head = Some(retained),
                        YieldingListCell::Nil => {
                            self.append(b"\"")?;
                            context.release_root(scan)?;
                            *work = Work::List {
                                cursor: *source,
                                head: None,
                                quoted: true,
                                first: true,
                            };
                            return Ok(false);
                        }
                        YieldingListCell::Improper => {
                            self.append(b"[")?;
                            context.release_root(scan)?;
                            *work = Work::List {
                                cursor: *source,
                                head: None,
                                quoted: false,
                                first: true,
                            };
                            return Ok(false);
                        }
                    }
                }
                let retained = head.expect("the scan stores a popped head before projection");
                let printable = context
                    .small_integer(retained)?
                    .is_some_and(printable_list_byte);
                if !printable {
                    self.append(b"[")?;
                    context.release_root(retained)?;
                    context.release_root(scan)?;
                    *work = Work::List {
                        cursor: *source,
                        head: None,
                        quoted: false,
                        first: true,
                    };
                } else {
                    context.release_root(retained)?;
                    *head = None;
                }
                Ok(false)
            }
            Work::List {
                cursor,
                head,
                quoted,
                first,
            } => {
                if head.is_none() {
                    match context.pop_list_root(*cursor)? {
                        YieldingListCell::Cons { head: retained } => *head = Some(retained),
                        YieldingListCell::Nil => {
                            self.append(if *quoted { b"\"" } else { b"]" })?;
                            context.release_root(*cursor)?;
                            return Ok(true);
                        }
                        YieldingListCell::Improper => {
                            self.reserve_stack(2)?;
                            self.append(b"|")?;
                            self.stack.push(Work::Punctuation(b"]"));
                            self.stack.push(Work::term(*cursor));
                            return Ok(true);
                        }
                    }
                }
                let retained = head.expect("list output retains its popped head");
                if *quoted {
                    let byte = context
                        .small_integer(retained)?
                        .ok_or(YieldingResumeFailure::Projection)?
                        as u8;
                    self.bytes
                        .try_reserve(2)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    if self.enter() {
                        if byte == b'\n' {
                            self.bytes.extend_from_slice(b"\\n");
                        } else {
                            if byte == b'"' {
                                self.bytes.push(b'\\');
                            }
                            self.bytes.push(byte);
                        }
                    }
                    context.release_root(retained)?;
                    *head = None;
                    Ok(false)
                } else {
                    self.reserve_stack(1)?;
                    if !*first {
                        self.append(b",")?;
                    }
                    *first = false;
                    self.stack.push(Work::term(retained));
                    *head = None;
                    Ok(false)
                }
            }
            Work::BinaryCheck { root, offset, len } => {
                if *offset == *len {
                    self.append(b"<<\"")?;
                    *work = Work::Binary {
                        root: *root,
                        offset: 0,
                        len: *len,
                        quoted: true,
                    };
                    return Ok(false);
                }
                let byte = context
                    .etf_bitstring_chunk(*root, *offset, 8)?
                    .ok_or(YieldingResumeFailure::Projection)?;
                if !(32..127).contains(&byte) {
                    self.append(b"<<")?;
                    *work = Work::Binary {
                        root: *root,
                        offset: 0,
                        len: *len,
                        quoted: false,
                    };
                } else {
                    *offset += 8;
                }
                Ok(false)
            }
            Work::Binary {
                root,
                offset,
                len,
                quoted,
            } => {
                if *offset == *len {
                    self.append(if *quoted { b"\">>" } else { b">>" })?;
                    context.release_root(*root)?;
                    return Ok(true);
                }
                let width = (*len - *offset).min(8) as u8;
                let byte = context
                    .etf_bitstring_chunk(*root, *offset, width)?
                    .ok_or(YieldingResumeFailure::Projection)?;
                if *quoted {
                    let mut text = [0; 2];
                    let mut text_len = 0;
                    if byte == u64::from(b'"') {
                        text[text_len] = b'\\';
                        text_len += 1;
                    }
                    text[text_len] = byte as u8;
                    text_len += 1;
                    self.append(&text[..text_len])?;
                } else {
                    let mut text = Vec::new();
                    if *offset != 0 {
                        text.push(b',');
                    }
                    text.extend_from_slice(byte.to_string().as_bytes());
                    if width != 8 {
                        text.extend_from_slice(format!(":{width}").as_bytes());
                    }
                    self.append(&text)?;
                }
                *offset += u64::from(width);
                // Binary octets debit after output, including the octet that
                // observes an exhausted counter. Trailing bits do not debit.
                if width == 8 {
                    self.enter();
                }
                Ok(false)
            }
            Work::Record {
                root,
                header,
                order,
                next,
                stage,
            } => {
                match *stage {
                    0 => {
                        self.atom(&header.module)?;
                        *stage = 1;
                    }
                    1 => {
                        self.append(b":")?;
                        *stage = 2;
                    }
                    2 => {
                        self.atom(&header.name)?;
                        *stage = 3;
                    }
                    3 => {
                        self.append(b"{")?;
                        *stage = 4;
                    }
                    _ => {
                        if *next == header.field_names.len() {
                            self.append(b"}")?;
                            context.release_root(*root)?;
                            return Ok(true);
                        }
                        self.reserve_stack(3)?;
                        self.bytes
                            .try_reserve(1)
                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                        let ordinal = order[*next].1;
                        let field = header.field_names[ordinal].clone();
                        let value = context.retain_etf_native_record_value_at(*root, ordinal)?;
                        if *next != 0 {
                            self.bytes.push(b',');
                        }
                        *next += 1;
                        self.stack.push(Work::term(value));
                        self.stack.push(Work::Punctuation(b"="));
                        self.stack.push(Work::Atom(field));
                    }
                }
                Ok(false)
            }
            Work::Atom(atom) => {
                // Reserve before the budget changes, so retry cannot debit a
                // native-record key twice after output allocation rejection.
                let text = atom_bytes(atom);
                self.bytes
                    .try_reserve(text.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                if self.enter() {
                    self.bytes.extend_from_slice(&text);
                    self.precision -= atom.as_str().len() as i64;
                    if self.precision <= 0 {
                        self.done = true;
                    }
                }
                Ok(true)
            }
            Work::Punctuation(bytes) => {
                self.append(bytes)?;
                Ok(true)
            }
            Work::Map(map) => {
                if matches!(map.phase, MapPhase::Snapshot) {
                    if map.cursor.is_none() {
                        map.cursor = Some(context.retain_etf_nil_root()?);
                    }
                    if map.snapshot.is_none() {
                        let source = map.source.ok_or(YieldingResumeFailure::BackendInvariant)?;
                        let snapshot = context
                            .open_map_snapshot(
                                source,
                                YieldingMapSnapshotDirection::Reverse,
                                YieldingMapSnapshotRole::Association,
                                dreamvm_error::YieldingMapSnapshotOrder::ExactKey,
                            )?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        map.snapshot = Some(snapshot);
                        map.source = None;
                    }
                    let cursor = map.cursor.expect("the snapshot has a resident accumulator");
                    match context.advance_map_snapshot(
                        map.snapshot.expect("the snapshot was opened"),
                        cursor,
                    )? {
                        YieldingMapSnapshotStep::Pending { reductions } => {
                            self.slice_reductions = self
                                .slice_reductions
                                .saturating_add(u32::try_from(reductions).unwrap_or(u32::MAX));
                            return Ok(false);
                        }
                        YieldingMapSnapshotStep::Advanced { has_more: true } => return Ok(false),
                        YieldingMapSnapshotStep::End
                        | YieldingMapSnapshotStep::Advanced { has_more: false } => {}
                    }
                    if map.expected > 32 {
                        *work = Work::MapSequence {
                            cursor,
                            head: None,
                            first: true,
                        };
                        return Ok(false);
                    }
                    map.phase = MapPhase::Collect;
                    return Ok(false);
                }
                if matches!(map.phase, MapPhase::Collect) {
                    let cursor = map
                        .cursor
                        .expect("the small-map observations remain rooted");
                    if map.pending_pair.is_none() {
                        match context.pop_list_root(cursor)? {
                            YieldingListCell::Cons { head } => map.pending_pair = Some(head),
                            YieldingListCell::Nil => {
                                if map.pairs.len() != map.expected {
                                    return Err(YieldingResumeFailure::BackendInvariant);
                                }
                                context.release_root(cursor)?;
                                map.cursor = None;
                                map.phase = MapPhase::Sort;
                                return Ok(false);
                            }
                            YieldingListCell::Improper => {
                                return Err(YieldingResumeFailure::BackendInvariant);
                            }
                        }
                    }
                    map.pairs
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let pair = map
                        .pending_pair
                        .expect("collection retains the exact association");
                    if map.pending_key.is_none() {
                        map.pending_key = Some(context.retain_tuple_element(pair, 0)?);
                    }
                    map.pairs.push(MapAssociation {
                        pair,
                        key: map.pending_key.take().expect("the key was retained"),
                    });
                    map.pending_pair = None;
                    return Ok(false);
                }
                if matches!(map.phase, MapPhase::Sort) {
                    if map.outer >= map.pairs.len() {
                        for pair in &map.pairs {
                            context.release_root(pair.key)?;
                        }
                        map.phase = MapPhase::Emit;
                        return Ok(false);
                    }
                    if map.inner == 0 {
                        map.outer += 1;
                        map.inner = map.outer;
                        return Ok(false);
                    }
                    let left = map.pairs[map.inner].key;
                    let right = map.pairs[map.inner - 1].key;
                    let order = match (context.atom_identity(left)?, context.atom_identity(right)?)
                    {
                        (Some(left), Some(right)) => {
                            dreamvm_term::atom_registry::try_intern_atom(&left)
                                .map_err(|_| YieldingResumeFailure::Allocation)?
                                .index()
                                .cmp(
                                    &dreamvm_term::atom_registry::try_intern_atom(&right)
                                        .map_err(|_| YieldingResumeFailure::Allocation)?
                                        .index(),
                                )
                        }
                        _ => match context.advance_semantic_pair(
                            left,
                            right,
                            YieldingSemanticPurpose::TotalOrder,
                            32,
                        )? {
                            YieldingSemanticStep::Pending { reductions } => {
                                self.slice_reductions =
                                    self.slice_reductions.saturating_add(reductions);
                                return Ok(false);
                            }
                            YieldingSemanticStep::Ready {
                                result: YieldingSemanticResult::Ordering(order),
                                reductions,
                            } => {
                                self.slice_reductions =
                                    self.slice_reductions.saturating_add(reductions);
                                order
                            }
                            _ => return Err(YieldingResumeFailure::BackendInvariant),
                        },
                    };
                    if order == std::cmp::Ordering::Less {
                        map.pairs.swap(map.inner, map.inner - 1);
                        map.inner -= 1;
                    } else {
                        map.outer += 1;
                        map.inner = map.outer;
                    }
                    return Ok(false);
                }
                if map.next == map.pairs.len() {
                    self.append(b"}")?;
                    return Ok(true);
                }
                self.reserve_stack(1)?;
                if map.next != 0 {
                    self.append(b",")?;
                }
                let pair = map.pairs[map.next].pair;
                map.next += 1;
                self.stack.push(Work::Association {
                    root: pair,
                    stage: 0,
                });
                Ok(false)
            }
            Work::MapSequence {
                cursor,
                head,
                first,
            } => {
                if head.is_none() {
                    match context.pop_list_root(*cursor)? {
                        YieldingListCell::Cons { head: pair } => *head = Some(pair),
                        YieldingListCell::Nil => {
                            self.append(b"}")?;
                            context.release_root(*cursor)?;
                            return Ok(true);
                        }
                        YieldingListCell::Improper => {
                            return Err(YieldingResumeFailure::BackendInvariant);
                        }
                    }
                }
                self.reserve_stack(1)?;
                if !*first {
                    self.append(b",")?;
                }
                *first = false;
                let pair = head
                    .take()
                    .expect("map traversal retains its popped association");
                self.stack.push(Work::Association {
                    root: pair,
                    stage: 0,
                });
                Ok(false)
            }
            Work::Association { root, stage } => {
                if *stage == 2 {
                    context.release_root(*root)?;
                    return Ok(true);
                }
                self.reserve_stack(1)?;
                self.bytes
                    .try_reserve(2)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let child = context.retain_tuple_element(*root, usize::from(*stage))?;
                if *stage == 1 {
                    self.bytes.extend_from_slice(b"=>");
                }
                *stage += 1;
                self.stack.push(Work::term(child));
                Ok(false)
            }
        }
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.system_limit {
            context.raise_system_limit()?;
            return Ok(YieldingBifStep::Complete { reductions });
        }
        if !self.suffix_added {
            if self.precision <= 0
                && !matches!(self.destination, PrinterDestination::MatchSpecDiagnostic)
            {
                self.append(b"... ")?;
            }
            self.suffix_added = true;
            self.remaining = Some(self.bytes.len());
        }
        if let PrinterDestination::Stdout { runtime } = &self.destination {
            let Some(runtime) = runtime.clone() else {
                // No host worker means no output attempt. The diagnostic
                // BIF still has its best-effort true result.
                context.return_term(&[], display_true)?;
                return Ok(YieldingBifStep::Complete { reductions });
            };
            self.append(b"\n")?;
            let bytes = std::mem::take(&mut self.bytes);
            let future = Box::pin(async move {
                // The request starts only when the canonical trap owner polls
                // this future. Host errors, worker cancellation, and contained
                // worker panics all preserve display/1's best-effort result.
                let worker = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runtime.spawn_blocking(move || {
                        let _ = crate::stdlib::write_display_string(std::io::stdout(), &bytes);
                    })
                }));
                if let Ok(worker) = worker {
                    let _ = worker.await;
                }
                dreamvm_error::TrapCompletion::Resume(Box::new(DisplayTrueCompletion))
            });
            return Ok(YieldingBifStep::Trap { future, reductions });
        }
        if matches!(self.destination, PrinterDestination::MatchSpecDiagnostic) {
            context.return_match_spec_diagnostic_bytes(&self.bytes)?;
            return Ok(YieldingBifStep::Complete { reductions });
        }
        let remaining = self
            .remaining
            .expect("rendering fixes the result byte count");
        if remaining == 0 {
            context.return_root(self.accumulator)?;
            return Ok(YieldingBifStep::Complete { reductions });
        }
        let start = remaining.saturating_sub(RESULT_BYTES_PER_SLICE);
        let bytes = &self.bytes[start..remaining];
        let accumulator = self.accumulator;
        context.replace_root(accumulator, &[accumulator], |builder, roots| {
            let mut list =
                builder.existing(roots.get(0).expect("the result accumulator is retained"))?;
            for byte in bytes.iter().rev().copied() {
                let value = builder.small(i64::from(byte))?;
                list = builder.cons(value, list)?;
            }
            builder.select_result(list)
        })?;
        self.remaining = Some(start);
        Ok(YieldingBifStep::Yielded {
            reductions: reductions.saturating_add(1),
        })
    }
}

struct DisplayTrueCompletion;

impl dreamvm_error::ResumeRecipe for DisplayTrueCompletion {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        // Only this terminal recipe is retried after a completed host effect.
        // It retains no output bytes and cannot submit another write.
        context.return_term_or_retry(self, display_true)
    }
}

fn display_true(
    builder: &mut dreamvm_term::TermBuilder<'_>,
    roots: dreamvm_term::TermBuildRootCohort<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    debug_assert!(roots.is_empty());
    let result = builder.atom(Atom::known("true"))?;
    builder.select_result(result)
}

impl YieldingBifContinuation for Printer {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        self.slice_reductions = 0;
        let mut steps = 0;
        let result = (|| {
            while !self.done && steps < WORK_PER_SLICE {
                if self.active.is_none() {
                    self.active = self.stack.pop();
                }
                let Some(mut work) = self.active.take() else {
                    self.done = true;
                    break;
                };
                let previous_stack_len = self.stack.len();
                let result = self.step(context, &mut work);
                match result {
                    Ok(true) => {}
                    Ok(false) => {
                        // Child tasks precede their parent continuation. The
                        // latter is retained as active unless a child exists.
                        if self.stack.len() == previous_stack_len {
                            self.active = Some(work);
                        } else {
                            self.stack.insert(previous_stack_len, work);
                            self.active = self.stack.pop();
                        }
                    }
                    Err(error) => {
                        self.active = Some(work);
                        return Err(error);
                    }
                }
                steps += 1;
            }
            let reductions = self
                .slice_reductions
                .saturating_add(steps.div_ceil(8) as u32);
            if self.done {
                self.publish(context, reductions)
            } else {
                Ok(YieldingBifStep::Yielded { reductions })
            }
        })();
        match result {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded {
                reductions: self
                    .slice_reductions
                    .saturating_add(steps.div_ceil(8) as u32),
            }),
            result => result,
        }
    }
}

fn reference_bytes(
    context: &mut YieldingResumeContext<'_>,
    reference: &dreamvm_term::Ref,
) -> Result<Option<Vec<u8>>, YieldingResumeFailure> {
    let Some(channel) = Printer::channel(context, &reference.node_atom())? else {
        return Ok(None);
    };
    Ok(Some(format_reference_identity(channel, reference)))
}

fn printable_list_byte(value: i64) -> bool {
    (0..=255).contains(&value)
        && (!(value < 32 || value == 127 || (128..160).contains(&value))
            || matches!(value, 32 | 10 | 9 | 13))
}

fn latin_lower(c: char) -> bool {
    c.is_ascii_lowercase() || ('\u{df}'..='\u{ff}').contains(&c) && c != '\u{f7}'
}

fn latin_upper(c: char) -> bool {
    c.is_ascii_uppercase() || ('\u{c0}'..='\u{de}').contains(&c) && c != '\u{d7}'
}

fn atom_bytes(atom: &Atom) -> Cow<'_, [u8]> {
    let name = atom.as_str();
    let mut chars = name.chars();
    let quoted = chars.next().is_none_or(|first| !latin_lower(first))
        || chars.any(|c| !(latin_lower(c) || latin_upper(c) || c.is_ascii_digit() || c == '_'));
    if !quoted {
        return Cow::Borrowed(name.as_bytes());
    }
    let mut bytes = Vec::new();
    bytes.push(b'\'');
    for c in name.chars() {
        let escape: Option<&[u8]> = match c {
            '\'' => Some(b"\\'"),
            '\\' => Some(b"\\\\"),
            '\n' => Some(b"\\n"),
            '\u{c}' => Some(b"\\f"),
            '\t' => Some(b"\\t"),
            '\r' => Some(b"\\r"),
            '\u{8}' => Some(b"\\b"),
            '\u{b}' => Some(b"\\v"),
            _ => None,
        };
        if let Some(escape) = escape {
            bytes.extend_from_slice(escape);
        } else if u32::from(c) < 32 || (128..160).contains(&u32::from(c)) {
            bytes.extend_from_slice(format!("\\{:03o}", u32::from(c)).as_bytes());
        } else {
            let mut encoded = [0; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut encoded).as_bytes());
        }
    }
    bytes.push(b'\'');
    Cow::Owned(bytes)
}

/// Canonical OTP reference spelling, with words in reverse wire order.
pub(crate) fn format_reference_identity(channel: u32, reference: &dreamvm_term::Ref) -> Vec<u8> {
    use std::fmt::Write as _;

    let mut text = format!("#Ref<{channel}");
    for id in reference.ids().iter().rev() {
        write!(&mut text, ".{id}").expect("writing a formatted word into String cannot fail");
    }
    text.push('>');
    text.into_bytes()
}

/// Canonical OTP PID spelling.
pub(crate) fn format_pid_identity(channel: u32, pid: &dreamvm_term::Pid) -> Vec<u8> {
    format!("<{channel}.{}.{}>", pid.id(), pid.serial()).into_bytes()
}

/// Canonical OTP port spelling.
pub(crate) fn format_port_identity(channel: u32, port: &dreamvm_term::Port) -> Vec<u8> {
    format!("#Port<{channel}.{}>", port.id()).into_bytes()
}

#[cfg(test)]
mod match_spec_diagnostic_tests {
    use super::format_match_spec_diagnostic_bytes;

    #[test]
    fn c_buffer_cap_keeps_split_utf8_as_bytes() {
        let template = format!("{}%T", "x".repeat(98));
        let message =
            format_match_spec_diagnostic_bytes(&template, Some("€".as_bytes()), None).unwrap();
        assert_eq!(message.as_bytes().len(), 99);
        assert_eq!(message.as_bytes()[98], 0xe2);
        assert!(std::str::from_utf8(message.as_bytes()).is_err());
    }

    #[test]
    fn mixed_otp_placeholders_keep_original_byte_order() {
        let message = format_match_spec_diagnostic_bytes(
            "Function %T/%d does_not_exist.",
            Some(b"'foo'"),
            Some(2),
        )
        .unwrap();
        assert_eq!(message.as_bytes(), b"Function 'foo'/2 does_not_exist.");
    }
}
