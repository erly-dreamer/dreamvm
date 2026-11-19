//! Selected regex projections and worker completions.

use std::borrow::Cow;
use std::sync::Arc;

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome, TermRef};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_term::{LexicalTermClass, MagicPayload, RegionSetTermProjectionRejection};

use super::{
    BsrMode, CaptureKey, CaptureSpec, CaptureType, CompileFlags, CompiledRegex, Engine,
    NewlineConvention, RegexError, RunOptions,
};
use crate::regex_registry::{RegexRegistry, SelectedRegexHandle};

// Private projection/build quanta bound physical work independently of OTP
// reductions. OTP erl_bif_re.c bills only matcher loops, not these adapters.
const SLICE_WORK: u32 = 4096;

/// Existing backend scan estimate, in subject bytes per reduction.
/// OTP itself accounts consumed PCRE loop iterations, not copied bytes.
const RE_SCAN_BYTES_PER_REDUCTION: usize = 128;

/// Bytes of a binary subject copied to the matcher in one step.
const BYTE_INPUT_WINDOW: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Compile,
    Import,
    Run,
    InternalRun,
    Inspect,
}

impl Operation {
    fn compiles(self) -> bool {
        matches!(self, Self::Compile | Self::Import)
    }
}

struct CompiledInput {
    payload: MagicPayload,
    captures: i64,
    unicode: bool,
    unicode_metadata: i64,
}

enum PatternInput {
    Inline,
    Compiled(CompiledInput),
    Invalid,
}

fn inspect_pattern(
    value: TermRef<'_>,
    registry: &Arc<RegexRegistry>,
) -> Result<PatternInput, RegionSetTermProjectionRejection> {
    let Some(arity) = value.tuple_arity()? else {
        return Ok(PatternInput::Inline);
    };
    if arity != 5 {
        return Ok(PatternInput::Invalid);
    }
    let tag = value
        .with_tuple_element(0, |field| field.as_atom())?
        .transpose()?
        .flatten();
    if tag.is_none_or(|tag| tag.as_str() != "re_pattern") {
        return Ok(PatternInput::Invalid);
    }
    let captures = value
        .with_tuple_element(1, |field| field.as_small())?
        .flatten();
    let unicode = value
        .with_tuple_element(2, |field| field.as_small())?
        .flatten();
    let crlf = value
        .with_tuple_element(3, |field| field.as_small())?
        .flatten();
    let (Some(captures), Some(unicode), Some(_)) = (captures, unicode, crlf) else {
        return Ok(PatternInput::Invalid);
    };
    let payload = value
        .with_tuple_element(4, |field| {
            field.with_joined(|joined| {
                joined.with_magic_ref(|reference, payload| {
                    payload
                        .downcast_ref::<SelectedRegexHandle>()
                        .filter(|handle| handle.reference() == reference)
                        .filter(|handle| handle.program_in(registry).is_some())
                        .map(|_| payload.clone())
                })
            })
        })?
        .transpose()?
        .flatten()
        .flatten();
    Ok(match payload {
        Some(payload) => PatternInput::Compiled(CompiledInput {
            payload,
            captures,
            unicode: unicode != 0,
            unicode_metadata: unicode,
        }),
        None => PatternInput::Invalid,
    })
}

pub(super) fn start<'call>(
    operation: Operation,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let mut first = true;
    if matches!(operation, Operation::InternalRun) {
        let valid = match args.with_term_ref(3, |value| value.as_atom()) {
            Ok(Ok(atom)) => atom.is_some_and(|atom| match atom.as_str() {
                "true" => true,
                "false" => {
                    first = false;
                    true
                }
                _ => false,
            }),
            Ok(Err(error)) => {
                return call
                    .raise(crate::arith::selected_projection_exception(error))
                    .expect("one internal regex projection installs one exception");
            }
            Err(error) => {
                return call
                    .raise(crate::arith::selected_access_exception(error))
                    .expect("one internal regex access installs one exception");
            }
        };
        if !valid {
            return call
                .raise(dreamvm_bif_traits::ExceptionSpec::Badarg)
                .expect("one internal regex admission installs one exception");
        }
    }
    let vm = crate::vm_registries::current_or_fallback();
    let pattern = if matches!(
        operation,
        Operation::Run | Operation::InternalRun | Operation::Inspect
    ) {
        let ordinal = usize::from(!matches!(operation, Operation::Inspect));
        match args.with_term_ref(ordinal, |value| inspect_pattern(value, &vm.regex_programs)) {
            Ok(Ok(pattern)) => pattern,
            Ok(Err(error)) => {
                return call
                    .raise(crate::arith::selected_projection_exception(error))
                    .expect("one regex projection installs one exception");
            }
            Err(error) => {
                return call
                    .raise(crate::arith::selected_access_exception(error))
                    .expect("one regex access installs one exception");
            }
        }
    } else {
        PatternInput::Inline
    };
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(RegexSeed {
        operation,
        argument_count: args.len(),
        vm,
        pattern,
        first,
    }))
}

struct RegexSeed {
    operation: Operation,
    argument_count: usize,
    vm: Arc<crate::VmRegistries>,
    pattern: PatternInput,
    first: bool,
}

impl YieldingBifSeed for RegexSeed {
    fn root_seed_count(&self) -> usize {
        self.argument_count + 3
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        if index < self.argument_count {
            Some(YieldingRootSeed::Argument(index))
        } else if index < self.root_seed_count() {
            Some(YieldingRootSeed::Nil)
        } else {
            None
        }
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        maps: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if roots.len() != self.root_seed_count() || !maps.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(self.argument_count)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        arguments.extend_from_slice(&roots[..self.argument_count]);
        Ok(Box::new(InputContinuation {
            operation: self.operation,
            arguments,
            vm: self.vm,
            pattern: self.pattern,
            options: Options::default(),
            parser: None,
            input: None,
            subject: None,
            validate_subject_unicode: false,
            first: self.first,
            global_options_ready: false,
            source: None,
            initialized: false,
            import_tag: None,
            import_validation: ImportValidation::Header,
            options_done: false,
            source_root: None,
            options_root: None,
            result_roots: [
                roots[self.argument_count],
                roots[self.argument_count + 1],
                roots[self.argument_count + 2],
            ],
            failure: None,
        }))
    }
}

/// One input's retained cursors. All resident values remain in the original
/// yielding holder; this state contains only opaque IDs and copied bytes.
struct ByteInput {
    frames: Vec<ByteFrame>,
    bytes: Vec<u8>,
    unicode: bool,
}
struct ByteFrame {
    root: YieldingRootId,
    integer: bool,
    bit_offset: u64,
}

impl ByteInput {
    fn new(
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
        unicode: bool,
    ) -> Result<Self, YieldingResumeFailure> {
        let mut frames = Vec::new();
        frames
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        frames.push(ByteFrame {
            root: context.retain_root(root)?,
            integer: false,
            bit_offset: 0,
        });
        Ok(Self {
            frames,
            bytes: Vec::new(),
            unicode,
        })
    }
    fn advance(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut u32,
    ) -> Result<Option<bool>, YieldingResumeFailure> {
        while *work < SLICE_WORK {
            let Some(frame) = self.frames.last_mut() else {
                return Ok(Some(true));
            };
            match context.etf_term_class(frame.root)? {
                LexicalTermClass::Nil => {
                    context.release_root(frame.root)?;
                    self.frames.pop();
                    *work += 1;
                }
                LexicalTermClass::ListCell => {
                    self.frames
                        .try_reserve(1)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let frame = self
                        .frames
                        .last_mut()
                        .expect("the reserved list frame remains present");
                    frame.integer = false;
                    match context.pop_list_root(frame.root)? {
                        YieldingListCell::Cons { head } => {
                            self.frames.push(ByteFrame {
                                root: head,
                                integer: true,
                                bit_offset: 0,
                            });
                            *work += 1;
                        }
                        _ => return Err(YieldingResumeFailure::BackendInvariant),
                    }
                }
                LexicalTermClass::Binary { bit_len } => {
                    if bit_len % 8 != 0 {
                        return Ok(Some(false));
                    }
                    if frame.bit_offset == bit_len {
                        context.release_root(frame.root)?;
                        self.frames.pop();
                        *work += 1;
                        continue;
                    }
                    // Copy a whole window of bytes at a time. The copy is the
                    // engine's way of handing the subject to the matcher, not
                    // work OTP bills, so one window uses one private unit however
                    // many bytes it carries.
                    let remaining = usize::try_from((bit_len - frame.bit_offset) / 8)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let count = remaining.min(BYTE_INPUT_WINDOW);
                    let offset = usize::try_from(frame.bit_offset / 8)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    self.bytes
                        .try_reserve(count)
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    let bytes = &mut self.bytes;
                    context
                        .with_binary_window(frame.root, offset, count, |window| {
                            bytes.extend_from_slice(window);
                        })?
                        .ok_or(YieldingResumeFailure::Projection)?;
                    frame.bit_offset += 8 * count as u64;
                    *work += 1;
                }
                LexicalTermClass::Integer if frame.integer => {
                    let Some(value) = context.small_integer(frame.root)? else {
                        return Ok(Some(false));
                    };
                    let mut encoded = [0_u8; 4];
                    let bytes = if self.unicode {
                        let Some(value) = u32::try_from(value).ok().and_then(char::from_u32) else {
                            return Ok(Some(false));
                        };
                        value.encode_utf8(&mut encoded).as_bytes()
                    } else {
                        let Ok(value) = u8::try_from(value) else {
                            return Ok(Some(false));
                        };
                        encoded[0] = value;
                        &encoded[..1]
                    };
                    self.bytes
                        .try_reserve(bytes.len())
                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                    self.bytes.extend_from_slice(bytes);
                    context.release_root(frame.root)?;
                    self.frames.pop();
                    *work += 8;
                }
                _ => return Ok(Some(false)),
            }
        }
        Ok(None)
    }
}

#[derive(Default)]
struct Options {
    compile: CompileFlags,
    run: RunOptions,
    named: Option<Vec<InputCaptureKey>>,
}
enum InputCaptureKey {
    Name(Vec<u8>),
    Index(usize),
}
struct OptionParser {
    gate: bool,
    cursor: YieldingRootId,
    head: Option<YieldingRootId>,
    fields: [Option<YieldingRootId>; 3],
    capture_cursor: Option<YieldingRootId>,
    capture_head: Option<YieldingRootId>,
    capture_name: Option<ByteInput>,
    capture_done: bool,
}

impl OptionParser {
    fn new(
        context: &mut YieldingResumeContext<'_>,
        options: YieldingRootId,
        gate: bool,
    ) -> Result<Self, YieldingResumeFailure> {
        Ok(Self {
            gate,
            cursor: context.retain_root(options)?,
            head: None,
            fields: [None; 3],
            capture_cursor: None,
            capture_head: None,
            capture_name: None,
            capture_done: false,
        })
    }
    fn advance(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        options: &mut Options,
        operation: Operation,
        work: &mut u32,
    ) -> Result<Option<bool>, YieldingResumeFailure> {
        while *work < SLICE_WORK {
            let head = match self.head {
                Some(head) => head,
                None => match context.pop_list_root(self.cursor)? {
                    YieldingListCell::Nil => return Ok(Some(true)),
                    YieldingListCell::Improper => return Ok(Some(false)),
                    YieldingListCell::Cons { head } => {
                        self.head = Some(head);
                        head
                    }
                },
            };
            if let Some(atom) = context.atom_identity(head)? {
                let accepted = apply_atom_option(options, atom.as_str(), operation);
                if !accepted {
                    return Ok(Some(false));
                }
            } else if let Some(arity) = context.tuple_arity(head)? {
                if !(2..=3).contains(&arity) {
                    return Ok(Some(false));
                }
                for (index, slot) in self.fields.iter_mut().enumerate().take(arity) {
                    if slot.is_none() {
                        *slot = Some(context.retain_tuple_element(head, index)?);
                    }
                }
                let fields = self.fields.map(|field| field);
                let Some(key) = context.atom_identity(fields[0].expect("tuple key retained"))?
                else {
                    return Ok(Some(false));
                };
                let value = fields[1].expect("tuple value retained");
                match key.as_str() {
                    "capture" if self.gate => {}
                    "newline" if arity == 2 => {
                        let Some(value) = context.atom_identity(value)? else {
                            return Ok(Some(false));
                        };
                        let Some(newline) = NewlineConvention::from_atom(value.as_str()) else {
                            return Ok(Some(false));
                        };
                        options.compile.newline = newline;
                        options.run.newline = Some(newline);
                    }
                    "capture" if !operation.compiles() => {
                        if arity == 3 {
                            let Some(ty) =
                                context.atom_identity(fields[2].expect("capture type retained"))?
                            else {
                                return Ok(Some(false));
                            };
                            options.run.capture_type = match ty.as_str() {
                                "index" => CaptureType::Index,
                                "list" => CaptureType::List,
                                "binary" => CaptureType::Binary,
                                _ => return Ok(Some(false)),
                            };
                        }
                        if !self.capture_done {
                            if let Some(atom) = context.atom_identity(value)? {
                                options.named = None;
                                options.run.capture_spec = match atom.as_str() {
                                    "all" => CaptureSpec::All,
                                    "first" => CaptureSpec::First,
                                    "none" => CaptureSpec::None,
                                    "all_but_first" => CaptureSpec::AllButFirst,
                                    "all_names" => CaptureSpec::AllNames,
                                    _ => return Ok(Some(false)),
                                };
                                self.capture_done = true;
                            } else {
                                if self.capture_cursor.is_none() {
                                    options.named = Some(Vec::new());
                                    self.capture_cursor = Some(context.retain_root(value)?);
                                }
                                while *work < SLICE_WORK {
                                    if let Some(name) = self.capture_name.as_mut() {
                                        match name.advance(context, work)? {
                                            Some(true) => {
                                                let name = self
                                                    .capture_name
                                                    .take()
                                                    .expect("completed name remains present");
                                                options
                                                    .named
                                                    .as_mut()
                                                    .expect("named spec remains present")
                                                    .push(InputCaptureKey::Name(name.bytes));
                                                context.release_root(
                                                    self.capture_head
                                                        .take()
                                                        .expect("capture head retained"),
                                                )?;
                                            }
                                            Some(false) => return Ok(Some(false)),
                                            None => return Ok(None),
                                        }
                                    }
                                    let keys =
                                        options.named.as_mut().expect("named spec remains present");
                                    keys.try_reserve(1)
                                        .map_err(|_| YieldingResumeFailure::Allocation)?;
                                    let element = match self.capture_head {
                                        Some(head) => head,
                                        None => match context.pop_list_root(
                                            self.capture_cursor.expect("capture list retained"),
                                        )? {
                                            YieldingListCell::Nil => {
                                                self.capture_done = true;
                                                break;
                                            }
                                            YieldingListCell::Improper => return Ok(Some(false)),
                                            YieldingListCell::Cons { head } => {
                                                self.capture_head = Some(head);
                                                head
                                            }
                                        },
                                    };
                                    if let Some(atom) = context.atom_identity(element)? {
                                        let mut bytes = Vec::new();
                                        bytes
                                            .try_reserve_exact(atom.as_str().len())
                                            .map_err(|_| YieldingResumeFailure::Allocation)?;
                                        bytes.extend_from_slice(atom.as_str().as_bytes());
                                        *work = work.saturating_add(bytes.len() as u32);
                                        keys.push(InputCaptureKey::Name(bytes));
                                    } else if let Some(index) = context.small_integer(element)? {
                                        let Some(index) = i32::try_from(index)
                                            .ok()
                                            .and_then(|index| usize::try_from(index).ok())
                                        else {
                                            return Ok(Some(false));
                                        };
                                        keys.push(InputCaptureKey::Index(index));
                                    } else {
                                        self.capture_name =
                                            Some(ByteInput::new(context, element, false)?);
                                        continue;
                                    }
                                    context.release_root(element)?;
                                    self.capture_head = None;
                                    *work += 8;
                                }
                                if !self.capture_done {
                                    return Ok(None);
                                }
                            }
                        }
                    }
                    "capture" | "return" if operation.compiles() && arity == 2 => {}
                    "offset" if !operation.compiles() && arity == 2 => {
                        let Some(offset) = context
                            .small_integer(value)?
                            .and_then(|value| i32::try_from(value).ok())
                            .and_then(|value| usize::try_from(value).ok())
                        else {
                            return Ok(Some(false));
                        };
                        options.run.offset = offset;
                    }
                    "match_limit" | "match_limit_recursion"
                        if !operation.compiles() && arity == 2 =>
                    {
                        if !context
                            .small_integer(value)?
                            .is_some_and(|value| (0..=i64::from(i32::MAX)).contains(&value))
                        {
                            return Ok(Some(false));
                        }
                    }
                    _ => return Ok(Some(false)),
                }
            } else {
                return Ok(Some(false));
            }
            for field in &mut self.fields {
                if let Some(root) = field.take() {
                    context.release_root(root)?
                }
            }
            if let Some(root) = self.capture_cursor.take() {
                context.release_root(root)?
            }
            self.capture_done = false;
            context.release_root(head)?;
            self.head = None;
            *work += 8;
        }
        Ok(None)
    }
}

fn apply_atom_option(options: &mut Options, name: &str, operation: Operation) -> bool {
    let compile = &mut options.compile;
    let run = &mut options.run;
    match name {
        "caseless" => compile.case_insensitive = true,
        "multiline" => compile.multi_line = true,
        "dotall" => compile.dot_matches_new_line = true,
        "extended" => compile.ignore_whitespace = true,
        "unicode" => compile.unicode = true,
        "ungreedy" => compile.swap_greed = true,
        "anchored" => {
            compile.anchored = true;
            run.anchored = true
        }
        "no_auto_capture" => compile.no_auto_capture = true,
        "firstline" => compile.firstline = true,
        "ucp" => compile.ucp = true,
        "dupnames" => compile.dupnames = true,
        "dollar_endonly" => compile.dollar_endonly = true,
        "bsr_anycrlf" => {
            compile.bsr = BsrMode::AnyCrLf;
            run.bsr = Some(BsrMode::AnyCrLf)
        }
        "bsr_unicode" => {
            compile.bsr = BsrMode::Unicode;
            run.bsr = Some(BsrMode::Unicode)
        }
        "export" if operation.compiles() => {
            compile.export = matches!(operation, Operation::Compile)
        }
        "newline" if operation.compiles() => {}
        "global" if !operation.compiles() => run.global = true,
        "notempty" if !operation.compiles() => run.notempty = true,
        "notempty_atstart" if !operation.compiles() => run.notempty_atstart = true,
        "notbol" if !operation.compiles() => run.notbol = true,
        "noteol" if !operation.compiles() => run.noteol = true,
        "report_errors" if !operation.compiles() => run.report_errors = true,
        "never_utf" | "no_start_optimize" if !operation.compiles() => {}
        _ => return false,
    }
    if !operation.compiles()
        && matches!(
            name,
            "caseless"
                | "dollar_endonly"
                | "dotall"
                | "dupnames"
                | "extended"
                | "firstline"
                | "multiline"
                | "never_utf"
                | "no_auto_capture"
                | "no_start_optimize"
                | "ucp"
                | "ungreedy"
                | "unicode"
        )
    {
        run.compile_only_opt = true;
    }
    true
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum WorkerFailure {
    Badarg,
    Badopt,
    SystemLimit,
    WorkerUnavailable,
}

fn install_failure(
    context: &mut YieldingResumeContext<'_>,
    failure: WorkerFailure,
) -> Result<(), YieldingResumeFailure> {
    match failure {
        WorkerFailure::Badarg => context.raise_badarg(),
        WorkerFailure::Badopt => context.raise_badopt(),
        WorkerFailure::SystemLimit => context.raise_system_limit(),
        WorkerFailure::WorkerUnavailable => context.raise_error(&[], |builder, _| {
            let reason = builder.atom(erly_symbols::Atom::known("rust_panic"))?;
            builder.select_result(reason)
        }),
    }
}

enum ImportValidation {
    Header,
    Checksum {
        root: YieldingRootId,
        len: usize,
        offset: usize,
        expected: u32,
        checksum: crc32fast::Hasher,
    },
    Complete,
}

/// Actual immutable worker input. Binary subjects keep their original lease;
/// converted iodata keeps the one buffer produced by its bounded traversal.
#[derive(Clone)]
enum SubjectBytes {
    Retained(dreamvm_term::RetainedBinaryRange),
    Copied(Arc<[u8]>),
}
impl Default for SubjectBytes {
    fn default() -> Self {
        Self::Copied(Arc::from([]))
    }
}
impl std::ops::Deref for SubjectBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Retained(range) => range.bytes(),
            Self::Copied(bytes) => bytes,
        }
    }
}

struct InputContinuation {
    operation: Operation,
    arguments: Vec<YieldingRootId>,
    vm: Arc<crate::VmRegistries>,
    pattern: PatternInput,
    options: Options,
    parser: Option<OptionParser>,
    input: Option<ByteInput>,
    subject: Option<SubjectBytes>,
    validate_subject_unicode: bool,
    first: bool,
    global_options_ready: bool,
    source: Option<Vec<u8>>,
    initialized: bool,
    import_tag: Option<YieldingRootId>,
    import_validation: ImportValidation,
    options_done: bool,
    source_root: Option<YieldingRootId>,
    options_root: Option<YieldingRootId>,
    result_roots: [YieldingRootId; 3],
    failure: Option<WorkerFailure>,
}

impl InputContinuation {
    fn validate_import(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut u32,
    ) -> Result<bool, YieldingResumeFailure> {
        if matches!(self.import_validation, ImportValidation::Header) {
            let root = context.retain_tuple_element(self.arguments[0], 1)?;
            let mut header = [0; 14];
            let valid = context
                .binary_len(root)?
                .is_some_and(|len| len >= header.len())
                && context.copy_binary_window(root, 0, &mut header)?;
            context.release_root(root)?;
            *work += 14;
            if !valid || &header[..8] != b"re-PCRE2" {
                self.failure = Some(WorkerFailure::Badarg);
                return Ok(true);
            }
            // erl_bif_re.c ignores the encoded field entirely for unknown
            // versions, including its type and checksum.
            if header[12] != 1 {
                let source = context.retain_tuple_element(self.arguments[0], 2)?;
                let binary = matches!(
                    context.etf_term_class(source)?,
                    LexicalTermClass::Binary { .. }
                );
                context.release_root(source)?;
                if !binary {
                    self.failure = Some(WorkerFailure::Badarg);
                }
                self.import_validation = ImportValidation::Complete;
                return Ok(true);
            }
            let root = context.retain_tuple_element(self.arguments[0], 4)?;
            let Some(len) = context.binary_len(root)? else {
                context.release_root(root)?;
                self.failure = Some(WorkerFailure::Badarg);
                return Ok(true);
            };
            self.import_validation = ImportValidation::Checksum {
                root,
                len,
                offset: 0,
                expected: u32::from_be_bytes(header[8..12].try_into().expect("fixed checksum")),
                checksum: crc32fast::Hasher::new(),
            };
        }
        if let ImportValidation::Checksum {
            root,
            len,
            offset,
            expected,
            checksum,
        } = &mut self.import_validation
        {
            while *offset < *len && *work < SLICE_WORK {
                let count = (*len - *offset).min((SLICE_WORK - *work) as usize);
                context
                    .with_binary_window(*root, *offset, count, |bytes| checksum.update(bytes))?
                    .ok_or(YieldingResumeFailure::Projection)?;
                *offset += count;
                *work += count as u32;
            }
            if *offset != *len {
                return Ok(false);
            }
            if checksum.clone().finalize() != *expected {
                self.failure = Some(WorkerFailure::Badarg);
            }
            context.release_root(*root)?;
            self.import_validation = ImportValidation::Complete;
        }
        Ok(true)
    }

    fn initialize(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut u32,
    ) -> Result<bool, YieldingResumeFailure> {
        if matches!(self.operation, Operation::Import) {
            if context.tuple_arity(self.arguments[0])? != Some(5) {
                self.failure = Some(WorkerFailure::Badarg);
                return Ok(true);
            }
            if self.import_tag.is_none() {
                self.import_tag = Some(context.retain_tuple_element(self.arguments[0], 0)?);
            }
            let tag = self.import_tag.expect("the import tag remains retained");
            let valid = context
                .atom_identity(tag)?
                .is_some_and(|tag| tag.as_str() == "re_exported_pattern");
            context.release_root(tag)?;
            self.import_tag = None;
            if !valid {
                self.failure = Some(WorkerFailure::Badarg);
                return Ok(true);
            }
            if !self.validate_import(context, work)? {
                return Ok(false);
            }
            if self.failure.is_some() {
                return Ok(true);
            }
            if self.source_root.is_none() {
                self.source_root = Some(context.retain_tuple_element(self.arguments[0], 2)?)
            }
            if self.options_root.is_none() {
                self.options_root = Some(context.retain_tuple_element(self.arguments[0], 3)?)
            }
        } else {
            let options = match self.operation {
                Operation::Compile if self.arguments.len() == 2 => Some(1),
                Operation::Run if self.arguments.len() == 3 => Some(2),
                Operation::InternalRun => Some(2),
                _ => None,
            };
            self.options_root = options.map(|index| self.arguments[index]);
            self.source_root = Some(self.arguments[if self.operation.compiles() { 0 } else { 1 }]);
        }
        if matches!(self.operation, Operation::Inspect) {
            if context
                .atom_identity(self.arguments[1])?
                .is_none_or(|key| key.as_str() != "namelist")
                || !matches!(self.pattern, PatternInput::Compiled(_))
            {
                self.failure = Some(WorkerFailure::Badarg);
            }
            self.options_done = true;
        }
        if let Some(options) = self.options_root {
            if self.parser.is_none() {
                self.parser = Some(OptionParser::new(
                    context,
                    options,
                    matches!(self.operation, Operation::Run | Operation::InternalRun),
                )?);
            }
        } else {
            self.options_done = true
        }
        self.initialized = true;
        Ok(true)
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.initialized {
            *work += 8;
            let initialized = self.initialize(context, work)?;
            if !initialized {
                return Ok(YieldingBifStep::Yielded { reductions: 0 });
            }
        }
        if self.failure.is_none() && !self.options_done {
            let parser = self
                .parser
                .as_mut()
                .expect("options cursor was initialized");
            match parser.advance(context, &mut self.options, self.operation, work)? {
                Some(true) if parser.gate => {
                    // The public admission pass precedes capture payload
                    // validation, preserving badopt precedence over badarg.
                    let replacement = OptionParser::new(
                        context,
                        self.options_root.expect("options root exists"),
                        false,
                    )?;
                    context.release_root(parser.cursor)?;
                    self.parser = Some(replacement);
                    self.options = Options::default();
                }
                Some(true) => {
                    context.release_root(parser.cursor)?;
                    self.parser = None;
                    self.options_done = true;
                }
                Some(false) => {
                    self.failure = Some(if parser.gate || self.operation.compiles() {
                        WorkerFailure::Badopt
                    } else {
                        WorkerFailure::Badarg
                    })
                }
                None => {}
            }
        }
        if self.failure.is_none()
            && self.options_done
            && !matches!(self.operation, Operation::Inspect)
        {
            let global = self.options.run.global;
            if global && matches!(self.pattern, PatternInput::Compiled(_)) {
                if self.options.run.compile_only_opt {
                    install_failure(context, WorkerFailure::Badarg)?;
                    return Ok(YieldingBifStep::Complete { reductions: 0 });
                }
                return global_call(
                    context,
                    GlobalRun {
                        subject: self.arguments[0],
                        original_pattern: None,
                        options: self.options_root.expect("global has an option list"),
                        need_clean: false,
                    },
                    self.arguments[1],
                    self.result_roots[1],
                    &mut self.global_options_ready,
                );
            }
            let unicode = match &self.pattern {
                PatternInput::Compiled(input) => input.unicode,
                _ => self.options.compile.unicode,
            };
            if !self.operation.compiles() && !global && self.subject.is_none() {
                if self.input.is_none() {
                    let class = context.etf_term_class(self.arguments[0])?;
                    let binary = matches!(class, LexicalTermClass::Binary { .. });
                    self.validate_subject_unicode = self.first
                        && unicode
                        && (!binary || matches!(self.options.run.capture_type, CaptureType::List));
                    if matches!(class, LexicalTermClass::Binary { bit_len } if bit_len % 8 != 0) {
                        self.failure = Some(WorkerFailure::Badarg);
                    } else if binary {
                        let source = context
                            .etf_iovec_binary_source(self.arguments[0])?
                            .ok_or(YieldingResumeFailure::Projection)?;
                        if source.etf_iovec_scattered_payload() {
                            let range =
                                dreamvm_term::RetainedBinaryRange::try_from_prepared_source(source)
                                    .map_err(|_| YieldingResumeFailure::Build)?;
                            self.subject = Some(SubjectBytes::Retained(range));
                        } else {
                            // Short copies are bounded; unaligned views retain
                            // the existing windowed normalization path.
                            self.input = Some(ByteInput::new(context, self.arguments[0], unicode)?);
                        }
                    } else {
                        self.input = Some(ByteInput::new(context, self.arguments[0], unicode)?);
                    }
                }
                if let Some(input) = self.input.as_mut() {
                    match input.advance(context, work)? {
                        Some(true) => {
                            let bytes = self
                                .input
                                .take()
                                .expect("completed subject remains present")
                                .bytes;
                            self.subject = Some(SubjectBytes::Copied(bytes.into()));
                        }
                        Some(false) => self.failure = Some(WorkerFailure::Badarg),
                        None => {}
                    }
                }
            }
            let needs_source = matches!(self.pattern, PatternInput::Inline);
            if self.failure.is_none()
                && (self.operation.compiles() || global || self.subject.is_some())
                && needs_source
                && self.source.is_none()
            {
                if self.input.is_none() {
                    self.input = Some(ByteInput::new(
                        context,
                        self.source_root.expect("source root initialized"),
                        unicode,
                    )?)
                }
                match self
                    .input
                    .as_mut()
                    .expect("pattern input exists")
                    .advance(context, work)?
                {
                    Some(true) => {
                        self.source = Some(
                            self.input
                                .take()
                                .expect("completed pattern remains present")
                                .bytes,
                        )
                    }
                    Some(false) => self.failure = Some(WorkerFailure::Badarg),
                    None => {}
                }
            }
            if self.options_done && matches!(self.pattern, PatternInput::Invalid) {
                self.failure = Some(WorkerFailure::Badarg);
            }
        }
        if let Some(failure) = self.failure {
            install_failure(context, failure)?;
            return Ok(YieldingBifStep::Complete { reductions: 0 });
        }
        let ready = self.options_done
            && (matches!(self.operation, Operation::Inspect)
                || ((self.operation.compiles()
                    || self.options.run.global
                    || self.subject.is_some())
                    && (!matches!(self.pattern, PatternInput::Inline) || self.source.is_some())));
        if !ready {
            return Ok(YieldingBifStep::Yielded { reductions: 0 });
        }
        let global = self.options.run.global.then(|| GlobalRun {
            subject: self.arguments[0],
            original_pattern: Some(self.arguments[1]),
            options: self.options_root.expect("global has an option list"),
            need_clean: self.options.run.compile_only_opt,
        });
        let job = RegexJob {
            operation: self.operation,
            vm: self.vm.clone(),
            pattern: std::mem::replace(&mut self.pattern, PatternInput::Invalid),
            options: std::mem::take(&mut self.options),
            subject: self.subject.take().unwrap_or_default(),
            validate_subject_unicode: self.validate_subject_unicode,
            source: self.source.take().unwrap_or_default(),
        };
        let operation = self.operation;
        let vm = self.vm.clone();
        let options_root = self.options_root;
        let result_roots = self.result_roots;
        let future = match dreamvm_resources::native_trap::trap_blocking_resume_future_with_source(
            std::sync::Mutex::new(Some(job)),
            |source, _cancel| {
                let job = {
                    source
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .expect("one admitted regex worker consumes its original job")
                };
                job.run()
            },
            move |result, _source| -> Box<dyn dreamvm_error::ResumeRecipe + Send> {
                Box::new(RegexResumeRecipe {
                    continuation: Box::new(ResultContinuation::new(
                        operation,
                        vm,
                        result.unwrap_or(Err(WorkerFailure::WorkerUnavailable)),
                        options_root,
                        result_roots,
                        global,
                    )),
                })
            },
        ) {
            Ok(future) => future,
            Err((_error, source)) => {
                let job = source
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .expect("refused admission retains the original regex job");
                self.pattern = job.pattern;
                self.options = job.options;
                self.subject = Some(job.subject);
                self.source = Some(job.source);
                return Ok(YieldingBifStep::Yielded { reductions: 0 });
            }
        };
        Ok(YieldingBifStep::RegexTrap {
            future,
            reductions: 0,
        })
    }
}

impl YieldingBifContinuation for InputContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        let step = match self.resume_inner(context, &mut work) {
            Err(YieldingResumeFailure::Allocation) => {
                self.failure = Some(WorkerFailure::SystemLimit);
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            Err(YieldingResumeFailure::Build | YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            other => other,
        };
        match step {
            Ok(YieldingBifStep::Yielded { reductions }) if work >= SLICE_WORK => {
                Ok(YieldingBifStep::BudgetExhausted { reductions })
            }
            other => other,
        }
    }
}

struct RegexResumeRecipe {
    continuation: Box<dyn YieldingBifContinuation + Send>,
}
impl dreamvm_error::ResumeRecipe for RegexResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.resume_regex_continuation(self.continuation)
    }
}

pub(crate) struct Capture {
    pub(crate) span: Option<(usize, usize)>,
    pub(crate) ty: CaptureType,
    pub(crate) list_failure: Option<ListFailure>,
}
#[derive(Clone, Copy)]
pub(crate) struct ListFailure {
    pub(crate) valid_end: usize,
    pub(crate) incomplete: bool,
}

pub(crate) enum RunResult {
    Nomatch,
    Match,
    Captures {
        #[cfg(test)]
        global: bool,
        matches: Vec<Vec<Capture>>,
    },
}

#[derive(Clone, Copy)]
struct GlobalRun {
    subject: YieldingRootId,
    original_pattern: Option<YieldingRootId>,
    options: YieldingRootId,
    need_clean: bool,
}

fn global_call(
    context: &mut YieldingResumeContext<'_>,
    source: GlobalRun,
    pattern: YieldingRootId,
    tuple: YieldingRootId,
    ready: &mut bool,
) -> Result<YieldingBifStep, YieldingResumeFailure> {
    if !*ready {
        context.replace_root(
            tuple,
            &[
                source.options,
                source.original_pattern.unwrap_or(source.options),
            ],
            |builder, roots| {
                let options = builder.existing(roots.get(0).unwrap())?;
                let clean = builder.atom(erly_symbols::Atom::known(if source.need_clean {
                    "true"
                } else {
                    "false"
                }))?;
                let tuple = if source.original_pattern.is_some() {
                    let original = builder.existing(roots.get(1).unwrap())?;
                    builder.tuple(&[options, clean, original])?
                } else {
                    builder.tuple(&[options, clean])?
                };
                builder.select_result(tuple)
            },
        )?;
        *ready = true;
    }
    Ok(YieldingBifStep::BeamTailCall {
        request: dreamvm_error::YieldingBeamTailCall::RegexGlobal {
            arguments: [source.subject, pattern, tuple],
        },
        reductions: 0,
    })
}
enum WorkerResult {
    Compiled {
        program: Arc<CompiledRegex>,
        source: Arc<[u8]>,
        export: bool,
    },
    CompileError {
        message: String,
        position: i64,
        report: bool,
    },
    Run {
        result: RunResult,
        subject: Option<SubjectBytes>,
        subject_len: usize,
        start: usize,
        unicode: bool,
    },
    Names(Vec<Arc<[u8]>>),
}

struct RegexJob {
    operation: Operation,
    vm: Arc<crate::VmRegistries>,
    pattern: PatternInput,
    options: Options,
    subject: SubjectBytes,
    validate_subject_unicode: bool,
    source: Vec<u8>,
}
impl RegexJob {
    fn run(mut self) -> Result<WorkerResult, WorkerFailure> {
        if let Some(keys) = self.options.named.take() {
            let mut named = Vec::new();
            named
                .try_reserve_exact(keys.len())
                .map_err(|_| WorkerFailure::SystemLimit)?;
            for key in keys {
                named.push(match key {
                    InputCaptureKey::Index(index) => CaptureKey::Index(index),
                    InputCaptureKey::Name(bytes) => CaptureKey::Name(
                        String::from_utf8(bytes).map_err(|_| WorkerFailure::Badarg)?,
                    ),
                })
            }
            self.options.run.capture_spec = CaptureSpec::Named(named);
        }
        if matches!(self.operation, Operation::Inspect) {
            let PatternInput::Compiled(input) = self.pattern else {
                return Err(WorkerFailure::Badarg);
            };
            let handle = input
                .payload
                .downcast_ref::<SelectedRegexHandle>()
                .ok_or(WorkerFailure::Badarg)?;
            let program = handle
                .program_in(&self.vm.regex_programs)
                .ok_or(WorkerFailure::Badarg)?;
            let names = match &program.engine {
                Engine::Fancy(regex) => super::sorted_group_names(regex),
                #[cfg(feature = "c-pcre2")]
                Engine::Pcre2(program) => program.sorted_names().to_vec(),
            };
            let mut encoded = Vec::new();
            encoded
                .try_reserve_exact(names.len())
                .map_err(|_| WorkerFailure::SystemLimit)?;
            encoded.extend(names.into_iter().map(|name| Arc::from(name.into_bytes())));
            return Ok(WorkerResult::Names(encoded));
        }
        let unicode = match &self.pattern {
            PatternInput::Compiled(input) => input.unicode,
            _ => self.options.compile.unicode,
        };
        if !self.operation.compiles()
            && !self.options.run.global
            && (self.options.run.offset > self.subject.len()
                || (self.validate_subject_unicode && std::str::from_utf8(&self.subject).is_err()))
        {
            return Err(WorkerFailure::Badarg);
        }
        let subject = self.subject;
        let output_unicode = match &self.pattern {
            PatternInput::Compiled(input) if self.options.run.global => input.unicode_metadata == 1,
            _ => unicode,
        };
        let execute = |engine: &Engine,
                       nonempty: Option<&Engine>,
                       engine_unicode: bool,
                       captures: Option<i64>,
                       options: &RunOptions| {
            let subject_str = if engine_unicode {
                Some(std::str::from_utf8(&subject).map_err(|_| WorkerFailure::Badarg)?)
            } else {
                None
            };
            run_engine(
                engine,
                nonempty,
                &subject,
                subject_str,
                engine_unicode,
                options,
                captures,
            )
            .map(|mut result| {
                annotate_list_conversion(&mut result, &subject, output_unicode);
                let subject_len = subject.len();
                let needs_subj = match &result {
                    RunResult::Captures { matches, .. } => matches.iter().flatten().any(|c| {
                        matches!(c.ty, CaptureType::Binary | CaptureType::List)
                            || c.list_failure.is_some()
                    }),
                    _ => false,
                };
                let subject = if needs_subj {
                    Some(subject.clone())
                } else {
                    None
                };
                WorkerResult::Run {
                    result,
                    subject,
                    subject_len,
                    start: options.offset,
                    unicode: output_unicode,
                }
            })
        };
        if let PatternInput::Compiled(input) = &self.pattern {
            let handle = input
                .payload
                .downcast_ref::<SelectedRegexHandle>()
                .ok_or(WorkerFailure::Badarg)?;
            let program = handle
                .program_in(&self.vm.regex_programs)
                .ok_or(WorkerFailure::Badarg)?;
            if self.options.run.compile_only_opt
                || self.options.run.newline.is_some_and(|newline| {
                    Some(newline) != program.engine.newline(program.flags.newline)
                })
                || self
                    .options
                    .run
                    .bsr
                    .is_some_and(|bsr| bsr != program.flags.bsr)
            {
                return Err(WorkerFailure::Badarg);
            }
            // PCRE2_ANCHORED constrains each requested search offset. A
            // compiled anchor is not an absolute subject-start assertion.
            self.options.run.anchored |= program.flags.anchored;
            return program.with_variant(
                self.options.run.notbol,
                self.options.run.noteol,
                false,
                self.options.run.anchored,
                |engine| {
                    let engine = engine.expect("ordinary match variants retain their engine");
                    let unicode = engine.unicode(program.flags.unicode);
                    if self.options.run.notempty || self.options.run.notempty_atstart {
                        program.with_variant(
                            self.options.run.notbol,
                            self.options.run.noteol,
                            true,
                            self.options.run.anchored
                                || (self.options.run.notempty_atstart
                                    && !self.options.run.notempty),
                            |nonempty| {
                                execute(
                                    engine,
                                    nonempty,
                                    unicode,
                                    Some(input.captures),
                                    &self.options.run,
                                )
                            },
                        )?
                    } else {
                        execute(
                            engine,
                            None,
                            unicode,
                            Some(input.captures),
                            &self.options.run,
                        )
                    }
                },
            )?;
        }
        if !matches!(self.pattern, PatternInput::Inline) {
            return Err(WorkerFailure::Badarg);
        }
        if unicode && std::str::from_utf8(&self.source).is_err() {
            if matches!(self.operation, Operation::Compile) {
                return Ok(WorkerResult::CompileError {
                    message: "UTF-8 error in pattern".to_owned(),
                    position: 0,
                    report: false,
                });
            }
            return Err(WorkerFailure::Badarg);
        }
        let text = decode_pattern(&self.source, unicode)?;
        let mut flags = self.options.compile;
        if !self.operation.compiles() && !self.options.run.global {
            flags.notbol = self.options.run.notbol;
            flags.noteol = self.options.run.noteol
        }
        match super::compile_engine(&text, &flags) {
            Ok(engine) if self.operation.compiles() || self.options.run.global => {
                let export = flags.export;
                Ok(WorkerResult::Compiled {
                    program: CompiledRegex::new(engine, text, flags),
                    source: self.source.into(),
                    export,
                })
            }
            Ok(engine) => {
                let nonempty = if self.options.run.notempty || self.options.run.notempty_atstart {
                    flags.notempty = true;
                    flags.anchored |=
                        self.options.run.notempty_atstart && !self.options.run.notempty;
                    match super::compile_engine(&text, &flags) {
                        Ok(engine) => Some(engine),
                        Err(error) if error.never_matches() => None,
                        #[cfg(feature = "c-pcre2")]
                        Err(RegexError::Allocation) => return Err(WorkerFailure::SystemLimit),
                        Err(_) => return Err(WorkerFailure::Badarg),
                    }
                } else {
                    None
                };
                execute(
                    &engine,
                    nonempty.as_ref(),
                    engine.unicode(flags.unicode),
                    None,
                    &self.options.run,
                )
            }
            #[cfg(feature = "c-pcre2")]
            Err(RegexError::Allocation) => Err(WorkerFailure::SystemLimit),
            Err(_) if matches!(self.operation, Operation::Import) => Err(WorkerFailure::Badarg),
            Err(error) if self.operation.compiles() || self.options.run.report_errors => {
                let (message, position) = error_message(&error);
                Ok(WorkerResult::CompileError {
                    message,
                    position,
                    report: !self.operation.compiles(),
                })
            }
            Err(_) => Err(WorkerFailure::Badarg),
        }
    }
}

/// OTP's Unicode list conversion reports a valid prefix and the unconverted
/// binary suffix for captures ending inside a scalar. Matching still uses the
/// program's mode, independently of the editable MP conversion metadata.
pub(crate) fn annotate_list_conversion(result: &mut RunResult, subject: &[u8], unicode: bool) {
    if !unicode {
        return;
    }
    let RunResult::Captures { matches, .. } = result else {
        return;
    };
    for capture in matches.iter_mut().flatten() {
        if !matches!(capture.ty, CaptureType::List) {
            continue;
        }
        if let Some((start, end)) = capture.span
            && let Err(error) = std::str::from_utf8(&subject[start..end])
        {
            capture.list_failure = Some(ListFailure {
                valid_end: start + error.valid_up_to(),
                incomplete: error.error_len().is_none(),
            });
        }
    }
}

pub(crate) fn decode_pattern(bytes: &[u8], unicode: bool) -> Result<String, WorkerFailure> {
    let mut text = String::new();
    text.try_reserve(
        bytes
            .len()
            .checked_mul(if unicode { 1 } else { 2 })
            .ok_or(WorkerFailure::SystemLimit)?,
    )
    .map_err(|_| WorkerFailure::SystemLimit)?;
    if unicode {
        text.push_str(std::str::from_utf8(bytes).map_err(|_| WorkerFailure::Badarg)?)
    } else {
        text.extend(bytes.iter().copied().map(char::from))
    }
    Ok(text)
}
pub(crate) fn error_message(error: &RegexError) -> (String, i64) {
    match error {
        #[cfg(feature = "c-pcre2")]
        RegexError::Allocation => {
            unreachable!("allocation failures settle before compile error formatting")
        }
        RegexError::Fancy(fancy_regex::Error::ParseError(position, error)) => {
            (error.to_string(), *position as i64)
        }
        RegexError::Fancy(error) => (error.to_string(), 0),
        RegexError::Unsupported(message, position) => ((*message).to_owned(), *position as i64),
        #[cfg(feature = "c-pcre2")]
        RegexError::Pcre2(message, position) => (message.clone(), *position as i64),
    }
}

/// OTP casts the editable small metadata through `int` into PCRE2's u32
/// count. PCRE2 then clamps its ovector count to 1..UINT16_MAX. This is the
/// engine's accepted metadata rule, independent of resident output sizing.
pub(super) fn capture_capacity(count: Option<i64>) -> Option<usize> {
    count.map(|count| (count as u32).wrapping_add(1).clamp(1, u32::from(u16::MAX)) as usize)
}

pub(crate) fn run_engine(
    engine: &Engine,
    nonempty: Option<&Engine>,
    subject: &[u8],
    subject_str: Option<&str>,
    unicode: bool,
    options: &RunOptions,
    count: Option<i64>,
) -> Result<RunResult, WorkerFailure> {
    match engine {
        Engine::Fancy(regex) => run_fancy(
            regex,
            nonempty.map(|engine| match engine {
                Engine::Fancy(regex) => regex,
                #[cfg(feature = "c-pcre2")]
                Engine::Pcre2(_) => unreachable!("nonempty flags preserve the regex backend"),
            }),
            subject,
            subject_str,
            unicode,
            options,
            count,
        ),
        #[cfg(feature = "c-pcre2")]
        Engine::Pcre2(program) => {
            let nonempty = nonempty.map(|engine| match engine {
                Engine::Pcre2(program) => program,
                Engine::Fancy(_) => unreachable!("nonempty flags preserve the regex backend"),
            });
            super::re_pcre2::run_selected(program, nonempty, subject, subject_str, options, count)
        }
    }
}

fn run_fancy(
    regex: &fancy_regex::Regex,
    nonempty: Option<&fancy_regex::Regex>,
    bytes: &[u8],
    subject_str: Option<&str>,
    unicode: bool,
    options: &RunOptions,
    count: Option<i64>,
) -> Result<RunResult, WorkerFailure> {
    let raw = bytes;
    let (text, remap) = if unicode {
        let text = if let Some(s) = subject_str {
            s.get(options.offset..).ok_or(WorkerFailure::Badarg)?;
            Cow::Borrowed(s)
        } else {
            let text = std::str::from_utf8(raw).map_err(|_| WorkerFailure::Badarg)?;
            text.get(options.offset..).ok_or(WorkerFailure::Badarg)?;
            Cow::Borrowed(text)
        };
        (text, None)
    } else if raw.is_ascii() {
        let text = Cow::Borrowed(std::str::from_utf8(raw).expect("ascii is valid utf-8"));
        (text, None)
    } else {
        let text = decode_pattern(raw, false)?;
        let mut remap = Vec::new();
        remap
            .try_reserve_exact(
                text.len()
                    .checked_add(1)
                    .ok_or(WorkerFailure::SystemLimit)?,
            )
            .map_err(|_| WorkerFailure::SystemLimit)?;
        for (index, byte) in raw.iter().copied().enumerate() {
            for _ in 0..char::from(byte).len_utf8() {
                remap.push(index)
            }
        }
        remap.push(raw.len());
        (Cow::Owned(text), Some(remap))
    };
    let start = remap.as_ref().map_or(options.offset, |remap| {
        remap
            .iter()
            .position(|&offset| offset == options.offset)
            .expect("a validated byte offset has a translated position")
    });
    let subject = super::Subject {
        text,
        remap,
        base: 0,
    };
    let spec = super::resolve_capture_spec(&options.capture_spec, regex);
    let has_named_keys = match spec.as_ref() {
        CaptureSpec::Named(keys) => keys.iter().any(|k| matches!(k, CaptureKey::Name(_))),
        _ => false,
    };
    let names = if has_named_keys {
        super::pattern_group_names(regex.as_str())
    } else {
        Vec::new()
    };
    let make_captures = |caps: &fancy_regex::Captures<'_>| -> Result<Vec<Capture>, WorkerFailure> {
        let participating = super::participating_group_count(caps);
        let size = match spec.as_ref() {
            CaptureSpec::All | CaptureSpec::AllNames => participating,
            CaptureSpec::AllButFirst => participating.saturating_sub(1),
            CaptureSpec::First => 1,
            CaptureSpec::None => 0,
            CaptureSpec::Named(keys) => keys.len(),
        };
        let mut captures = Vec::new();
        captures
            .try_reserve_exact(size)
            .map_err(|_| WorkerFailure::SystemLimit)?;
        let capture = |matched: Option<fancy_regex::Match<'_>>| Capture {
            span: matched.map(|matched| {
                (
                    subject.orig_offset(matched.start()),
                    subject.orig_offset(matched.end()),
                )
            }),
            ty: options.capture_type,
            list_failure: None,
        };
        match spec.as_ref() {
            CaptureSpec::All | CaptureSpec::AllNames => {
                for index in 0..participating {
                    captures.push(capture(caps.get(index)))
                }
            }
            CaptureSpec::AllButFirst => {
                for index in 1..participating {
                    captures.push(capture(caps.get(index)))
                }
            }
            CaptureSpec::First => captures.push(capture(caps.get(0))),
            CaptureSpec::None => {}
            CaptureSpec::Named(keys) => {
                for key in keys {
                    let matched = match key {
                        CaptureKey::Name(name) => super::resolve_named_capture(caps, &names, name),
                        CaptureKey::Index(index) => {
                            (*index < caps.len()).then(|| caps.get(*index)).flatten()
                        }
                    };
                    captures.push(capture(matched));
                }
            }
        }
        Ok(captures)
    };
    // The committed engine oracle retains its adapter-level global reference.
    // Production global calls transfer to the loaded re:grun/3 before a worker.
    #[cfg(test)]
    if options.global {
        // This raw walker serves only the flag-free committed engine oracle.
        // The real CLI differential exercises nonempty modes through re:grun.
        assert!(
            !options.notempty && !options.notempty_atstart,
            "global nonempty modes require the real re:grun helper"
        );
        let mut output = Vec::new();
        let mut matched = false;
        let mut position = start;
        loop {
            let caps = regex
                .captures_from_pos(&subject.text, position)
                .ok()
                .flatten();
            let Some(caps) = caps else { break };
            let Some(full) = caps.get(0) else { break };
            if capture_capacity(count)
                .is_some_and(|capacity| super::participating_group_count(&caps) > capacity)
            {
                break;
            }
            let empty = full.start() == full.end();
            matched = true;
            if !super::captures_nothing(&spec) {
                output
                    .try_reserve(1)
                    .map_err(|_| WorkerFailure::SystemLimit)?;
                output.push(make_captures(&caps)?);
            }
            if empty {
                let Some(next) = subject.text[full.end()..].chars().next() else {
                    break;
                };
                position = full.end() + next.len_utf8();
            } else {
                position = full.end();
            }
        }
        return Ok(if !matched {
            RunResult::Nomatch
        } else if super::captures_nothing(&spec) {
            RunResult::Match
        } else {
            RunResult::Captures {
                global: true,
                matches: output,
            }
        });
    }
    let Some(caps) = super::find_match(regex, nonempty, &subject.text, start, options) else {
        return Ok(RunResult::Nomatch);
    };
    if capture_capacity(count)
        .is_some_and(|capacity| super::participating_group_count(&caps) > capacity)
    {
        return Ok(RunResult::Nomatch);
    }
    if super::captures_nothing(&spec) {
        return Ok(RunResult::Match);
    }
    let mut matches = Vec::new();
    matches
        .try_reserve_exact(1)
        .map_err(|_| WorkerFailure::SystemLimit)?;
    matches.push(make_captures(&caps)?);
    Ok(RunResult::Captures {
        #[cfg(test)]
        global: false,
        matches,
    })
}

struct ResultContinuation {
    operation: Operation,
    vm: Arc<crate::VmRegistries>,
    result: Result<WorkerResult, WorkerFailure>,
    options_root: Option<YieldingRootId>,
    roots: [YieldingRootId; 3],
    payload: Option<(dreamvm_term::Ref, MagicPayload)>,
    initialized: bool,
    capture_index: usize,
    list_position: Option<usize>,
    /// The matcher's scan has been billed.
    scan_billed: bool,
    global: Option<GlobalRun>,
    global_options_ready: bool,
}

impl ResultContinuation {
    fn new(
        operation: Operation,
        vm: Arc<crate::VmRegistries>,
        result: Result<WorkerResult, WorkerFailure>,
        options_root: Option<YieldingRootId>,
        roots: [YieldingRootId; 3],
        global: Option<GlobalRun>,
    ) -> Self {
        Self {
            operation,
            vm,
            result,
            options_root,
            roots,
            payload: None,
            initialized: false,
            capture_index: 0,
            list_position: None,
            scan_billed: false,
            global,
            global_options_ready: false,
        }
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut u32,
        reductions: &mut u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if let Err(failure) = self.result {
            install_failure(context, failure)?;
            return Ok(YieldingBifStep::Complete {
                reductions: *reductions,
            });
        }
        let result = self.result.as_ref().expect("worker failure settled above");
        if !self.scan_billed {
            self.scan_billed = true;
            if let WorkerResult::Run {
                result: run,
                subject_len,
                start,
                ..
            } = result
            {
                // Preserve the backend's scan estimate for this primitive
                // invocation. OTP erl_bif_re.c instead bills consumed PCRE
                // loop iterations; the real grun helper supplies its own
                // calls and returns. Never count an earlier offset prefix.
                let scanned = match run {
                    RunResult::Nomatch => subject_len.saturating_sub(*start),
                    RunResult::Match => 0,
                    RunResult::Captures { matches, .. } => matches
                        .iter()
                        .flat_map(|captures| captures.iter())
                        .filter_map(|capture| capture.span.map(|(_, end)| end))
                        .max()
                        .unwrap_or(*start)
                        .saturating_sub(*start),
                };
                *reductions =
                    u32::try_from(scanned / RE_SCAN_BYTES_PER_REDUCTION).unwrap_or(u32::MAX);
            }
        }
        match result {
            WorkerResult::Compiled {
                program,
                source,
                export,
            } => {
                if *export {
                    let options = self.options_root.expect("export has an options argument");
                    context.return_term(&[options], |builder, roots| {
                        let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                        let tag = builder.atom(erly_symbols::Atom::known("re_exported_pattern"))?;
                        // erl_bif_re.c accepts an unknown encoding version by
                        // recompiling the original source and options. The
                        // Rust backend exports that portable fallback instead
                        // of claiming to serialize a PCRE2 program.
                        let mut header = *b"re-PCRE2\0\0\0\0\0\0";
                        header[13] = u8::from(program.flags.unicode);
                        let header = builder.shared_binary_window(Arc::from(header), 0, 14)?;
                        let empty = builder.shared_binary_window(Arc::from([]), 0, 0)?;
                        let source =
                            builder.shared_binary_window(source.clone(), 0, source.len())?;
                        let options = builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let exported = builder.tuple(&[tag, header, source, options, empty])?;
                        let result = builder.tuple(&[ok, exported])?;
                        builder.select_result(result)
                    })?;
                } else {
                    if self.payload.is_none() {
                        let reference = self.vm.mint_magic_ref();
                        match self
                            .vm
                            .regex_programs
                            .prepare_selected(reference.clone(), program.clone())
                        {
                            Ok(payload) => self.payload = Some((reference, payload)),
                            Err(_) => {
                                self.result = Err(WorkerFailure::SystemLimit);
                                return Ok(YieldingBifStep::Yielded {
                                    reductions: *reductions,
                                });
                            }
                        }
                    }
                    let (reference, payload) = self
                        .payload
                        .as_ref()
                        .expect("prepared regex payload retained");
                    let captures = program.engine.nsub();
                    let unicode = i64::from(program.flags.unicode);
                    let crlf = i64::from(program.engine.crlf(program.flags.newline));
                    if let Some(global) = self.global {
                        if !self.initialized {
                            context.replace_root(self.roots[0], &[], |builder, _| {
                                let tag = builder.atom(erly_symbols::Atom::known("re_pattern"))?;
                                let captures = builder.small(captures)?;
                                let unicode = builder.small(unicode)?;
                                let crlf = builder.small(crlf)?;
                                let reference =
                                    builder.magic_reference(reference.clone(), payload.clone())?;
                                let pattern =
                                    builder.tuple(&[tag, captures, unicode, crlf, reference])?;
                                builder.select_result(pattern)
                            })?;
                            self.initialized = true;
                        }
                        return global_call(
                            context,
                            global,
                            self.roots[0],
                            self.roots[1],
                            &mut self.global_options_ready,
                        );
                    }
                    context.return_term(&[], |builder, _| {
                        let tag = builder.atom(erly_symbols::Atom::known("re_pattern"))?;
                        let captures = builder.small(captures)?;
                        let unicode = builder.small(unicode)?;
                        let crlf = builder.small(crlf)?;
                        let reference =
                            builder.magic_reference(reference.clone(), payload.clone())?;
                        let pattern = builder.tuple(&[tag, captures, unicode, crlf, reference])?;
                        let result = if matches!(self.operation, Operation::Import) {
                            pattern
                        } else {
                            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                            builder.tuple(&[ok, pattern])?
                        };
                        builder.select_result(result)
                    })?;
                }
            }
            WorkerResult::CompileError {
                message,
                position,
                report,
            } => {
                if !self.initialized {
                    self.list_position = Some(message.len());
                    self.initialized = true
                }
                while *work < SLICE_WORK {
                    let end = self
                        .list_position
                        .expect("error message cursor initialized");
                    let Some(scalar) = message[..end].chars().next_back() else {
                        break;
                    };
                    prepend_scalar(context, self.roots[0], scalar as i64)?;
                    self.list_position = Some(end - scalar.len_utf8());
                    *work += 8;
                }
                if self.list_position != Some(0) {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: *reductions,
                    });
                }
                context.return_term(&[self.roots[0]], |builder, roots| {
                    let error = builder.atom(erly_symbols::Atom::known("error"))?;
                    let message =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let position = builder.signed_integer(*position)?;
                    let reason = builder.tuple(&[message, position])?;
                    let reason = if *report {
                        let compile = builder.atom(erly_symbols::Atom::known("compile"))?;
                        builder.tuple(&[compile, reason])?
                    } else {
                        reason
                    };
                    let result = builder.tuple(&[error, reason])?;
                    builder.select_result(result)
                })?;
            }
            WorkerResult::Names(names) => {
                if !self.initialized {
                    self.capture_index = names.len();
                    self.initialized = true
                }
                while self.capture_index > 0 && *work < SLICE_WORK {
                    let name = &names[self.capture_index - 1];
                    context.replace_root(self.roots[0], &[self.roots[0]], |builder, roots| {
                        let tail = builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        let name = builder.shared_binary_window(name.clone(), 0, name.len())?;
                        let result = builder.cons(name, tail)?;
                        builder.select_result(result)
                    })?;
                    self.capture_index -= 1;
                    *work += 8;
                }
                if self.capture_index > 0 {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: *reductions,
                    });
                }
                context.return_term(&[self.roots[0]], |builder, roots| {
                    let tag = builder.atom(erly_symbols::Atom::known("namelist"))?;
                    let names =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let result = builder.tuple(&[tag, names])?;
                    builder.select_result(result)
                })?;
            }
            WorkerResult::Run {
                result: RunResult::Nomatch,
                ..
            } => return_atom(context, "nomatch")?,
            WorkerResult::Run {
                result: RunResult::Match,
                ..
            } => return_atom(context, "match")?,
            WorkerResult::Run {
                result: RunResult::Captures { matches, .. },
                subject,
                unicode,
                ..
            } => {
                let [captures] = matches.as_slice() else {
                    return Err(YieldingResumeFailure::BackendInvariant);
                };
                if !self.initialized {
                    clear_list(context, self.roots[1])?;
                    self.capture_index = captures.len();
                    self.initialized = true;
                }
                while self.capture_index > 0 && *work < SLICE_WORK {
                    let capture = &captures[self.capture_index - 1];
                    if matches!(capture.ty, CaptureType::List) {
                        let (start, captured_end) = capture.span.unwrap_or((0, 0));
                        let end = capture
                            .list_failure
                            .map_or(captured_end, |failure| failure.valid_end);
                        if self.list_position.is_none() {
                            clear_list(context, self.roots[0])?;
                            self.list_position = Some(end)
                        }
                        let subject_bytes = subject
                            .as_deref()
                            .expect("subject present for list captures");
                        while self.list_position.expect("capture cursor initialized") > start
                            && *work < SLICE_WORK
                        {
                            let mut batch_scalars = [0i64; 64];
                            let mut batch_len = 0;
                            let mut curr_pos =
                                self.list_position.expect("capture cursor initialized");
                            while curr_pos > start
                                && batch_len < 64
                                && *work + (batch_len as u32 + 1) * 8 <= SLICE_WORK
                            {
                                let (scalar, width) = if *unicode {
                                    let mut scalar_start = curr_pos - 1;
                                    while scalar_start > start
                                        && subject_bytes[scalar_start] & 0xc0 == 0x80
                                    {
                                        scalar_start -= 1;
                                    }
                                    let text =
                                        std::str::from_utf8(&subject_bytes[scalar_start..curr_pos])
                                            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
                                    let scalar = text
                                        .chars()
                                        .next_back()
                                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                                    (scalar as i64, scalar.len_utf8())
                                } else {
                                    (i64::from(subject_bytes[curr_pos - 1]), 1)
                                };
                                batch_scalars[batch_len] = scalar;
                                batch_len += 1;
                                curr_pos -= width;
                            }
                            if batch_len == 0 {
                                break;
                            }
                            context.replace_root(
                                self.roots[0],
                                &[self.roots[0]],
                                |builder, roots| {
                                    let mut tail = builder.existing(roots.get(0).ok_or(
                                        dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                    )?)?;
                                    for &scalar in &batch_scalars[..batch_len] {
                                        let head = builder.small(scalar)?;
                                        tail = builder.cons(head, tail)?;
                                    }
                                    builder.select_result(tail)
                                },
                            )?;
                            self.list_position = Some(curr_pos);
                            *work += (batch_len as u32) * 8;
                        }
                        if self.list_position != Some(start) {
                            return Ok(YieldingBifStep::Yielded {
                                reductions: *reductions,
                            });
                        }
                        context.replace_root(
                            self.roots[1],
                            &[self.roots[0], self.roots[1]],
                            |builder, roots| {
                                let list = builder.existing(roots.get(0).ok_or(
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                )?)?;
                                let head = if let Some(failure) = capture.list_failure {
                                    let tag = builder.atom(erly_symbols::Atom::known(
                                        if failure.incomplete {
                                            "incomplete"
                                        } else {
                                            "error"
                                        },
                                    ))?;
                                    let rest = match subject.as_ref().expect("subject present for list captures") {
                                        SubjectBytes::Copied(bytes) => builder.shared_binary_window(bytes.clone(), end, captured_end - end)?,
                                        SubjectBytes::Retained(range) => builder.retained_binary_range(
                                            &range.checked_byte_subrange(end, captured_end - end)
                                                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?
                                        )?,
                                    };
                                    builder.tuple(&[tag, list, rest])?
                                } else {
                                    list
                                };
                                let tail = builder.existing(roots.get(1).ok_or(
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                )?)?;
                                let result = builder.cons(head, tail)?;
                                builder.select_result(result)
                            },
                        )?;
                        self.list_position = None;
                    } else {
                        context.replace_root(
                            self.roots[1],
                            &[self.roots[1]],
                            |builder, roots| {
                                let tail = builder.existing(roots.get(0).ok_or(
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                                )?)?;
                                let head = match capture.ty {
                                    CaptureType::Index => {
                                        let (start, length) =
                                            capture.span.map_or((-1, 0), |(start, end)| {
                                                (start as i64, (end - start) as i64)
                                            });
                                        let start = builder.signed_integer(start)?;
                                        let length = builder.signed_integer(length)?;
                                        builder.tuple(&[start, length])?
                                    }
                                    CaptureType::Binary => {
                                        let (start, end) = capture.span.unwrap_or((0, 0));
                                        match subject.as_ref().expect("subject present for binary captures") {
                                            SubjectBytes::Copied(bytes) => builder.shared_binary_window(bytes.clone(), start, end - start)?,
                                            SubjectBytes::Retained(range) => builder.retained_binary_range(
                                                &range.checked_byte_subrange(start, end - start)
                                                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?
                                            )?,
                                        }
                                    }
                                    CaptureType::List => {
                                        unreachable!("list capture handled above")
                                    }
                                };
                                let result = builder.cons(head, tail)?;
                                builder.select_result(result)
                            },
                        )?;
                    }
                    self.capture_index -= 1;
                    *work += 8;
                }
                if self.capture_index > 0 {
                    return Ok(YieldingBifStep::Yielded {
                        reductions: *reductions,
                    });
                }
                return_match(context, self.roots[1])?;
            }
        }
        Ok(YieldingBifStep::Complete {
            reductions: *reductions,
        })
    }
}

impl YieldingBifContinuation for ResultContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0;
        let mut reductions = 0;
        let step = match self.resume_inner(context, &mut work, &mut reductions) {
            Err(
                YieldingResumeFailure::Allocation
                | YieldingResumeFailure::Build
                | YieldingResumeFailure::RootInventory,
            ) => Ok(YieldingBifStep::Yielded { reductions }),
            other => other,
        };
        match step {
            Ok(YieldingBifStep::Yielded { reductions }) if work >= SLICE_WORK => {
                Ok(YieldingBifStep::BudgetExhausted { reductions })
            }
            other => other,
        }
    }
}

fn clear_list(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<(), YieldingResumeFailure> {
    context.replace_root(root, &[], |builder, _| {
        let nil = builder.nil()?;
        builder.select_result(nil)
    })
}
fn prepend_scalar(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
    scalar: i64,
) -> Result<(), YieldingResumeFailure> {
    context.replace_root(root, &[root], |builder, roots| {
        let tail = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let head = builder.small(scalar)?;
        let result = builder.cons(head, tail)?;
        builder.select_result(result)
    })
}
fn return_atom(
    context: &mut YieldingResumeContext<'_>,
    name: &'static str,
) -> Result<(), YieldingResumeFailure> {
    context.return_term(&[], |builder, _| {
        let value = builder.atom(erly_symbols::Atom::known(name))?;
        builder.select_result(value)
    })
}
fn return_match(
    context: &mut YieldingResumeContext<'_>,
    root: YieldingRootId,
) -> Result<(), YieldingResumeFailure> {
    context.return_term(&[root], |builder, roots| {
        let tag = builder.atom(erly_symbols::Atom::known("match"))?;
        let captures = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let result = builder.tuple(&[tag, captures])?;
        builder.select_result(result)
    })
}

#[cfg(test)]
mod oracle_tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Oracle {
        provenance: Provenance,
        entries: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Provenance {
        otp_version: String,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        subject: String,
        pattern: String,
        capture: Selection,
        capture_type: String,
        #[serde(default)]
        global: bool,
        expected: Expected,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Selection {
        Keyword(String),
        Names(Vec<String>),
    }
    #[derive(serde::Deserialize)]
    #[serde(tag = "kind")]
    enum Expected {
        #[serde(rename = "nomatch")]
        Nomatch,
        #[serde(rename = "match_groups")]
        Groups { groups: Vec<Span> },
        #[serde(rename = "match_binaries")]
        Binaries { binaries: Vec<String> },
        #[serde(rename = "match_lists")]
        Lists { lists: Vec<String> },
        #[serde(rename = "match_global_index")]
        Global { matches: Vec<Vec<Span>> },
    }
    #[derive(Debug, serde::Deserialize)]
    struct Span {
        start: i64,
        len: i64,
    }

    fn spans(captures: &[Capture]) -> Vec<(i64, i64)> {
        captures
            .iter()
            .map(|capture| {
                capture
                    .span
                    .map_or((-1, 0), |(start, end)| (start as i64, (end - start) as i64))
            })
            .collect()
    }
    fn expected_spans(captures: &[Span]) -> Vec<(i64, i64)> {
        captures
            .iter()
            .map(|capture| (capture.start, capture.len))
            .collect()
    }

    /// Preserve the committed OTP engine oracle independently of resident
    /// terms. Actual compile/run/wrapper authority uses the real CLI fixture.
    #[test]
    fn re_run_matches_c_beam_pcre2_oracle() {
        let oracle: Oracle = toml::from_str(include_str!("../tests/oracles/re_oracle.toml"))
            .expect("committed oracle parses");
        assert_eq!(oracle.provenance.otp_version, "29.0.5");
        assert!(!oracle.entries.is_empty(), "re_oracle.toml has no entries");
        let total_entries = oracle.entries.len();
        let mut dispatched = 0usize;
        for entry in oracle.entries {
            let capture_spec = match entry.capture {
                Selection::Names(names) => {
                    CaptureSpec::Named(names.into_iter().map(CaptureKey::Name).collect())
                }
                Selection::Keyword(keyword) => match keyword.as_str() {
                    "all" => CaptureSpec::All,
                    "first" => CaptureSpec::First,
                    "none" => CaptureSpec::None,
                    "all_but_first" => CaptureSpec::AllButFirst,
                    "all_names" => CaptureSpec::AllNames,
                    other => panic!("unknown oracle capture {other}"),
                },
            };
            let capture_type = match entry.capture_type.as_str() {
                "index" => CaptureType::Index,
                "binary" => CaptureType::Binary,
                "list" => CaptureType::List,
                other => panic!("unknown oracle type {other}"),
            };
            let options = RunOptions {
                capture_spec,
                capture_type,
                global: entry.global,
                ..RunOptions::default()
            };
            let flags = CompileFlags::default();
            let pattern =
                decode_pattern(entry.pattern.as_bytes(), false).expect("oracle source projects");
            let engine = super::super::compile_engine(&pattern, &flags)
                .unwrap_or_else(|_| panic!("{} failed to compile", entry.name));
            let subject: Arc<[u8]> = entry.subject.into_bytes().into();
            let result = run_engine(&engine, None, &subject, None, false, &options, None)
                .expect("oracle matching completes");
            match (entry.expected, result) {
                (Expected::Nomatch, RunResult::Nomatch) => {}
                (
                    Expected::Groups { groups },
                    RunResult::Captures {
                        global: false,
                        matches,
                    },
                ) => {
                    assert_eq!(
                        spans(&matches[0]),
                        expected_spans(&groups),
                        "{}",
                        entry.name
                    );
                }
                (
                    Expected::Global { matches: expected },
                    RunResult::Captures {
                        global: true,
                        matches,
                    },
                ) => {
                    assert_eq!(
                        matches
                            .iter()
                            .map(|captures| spans(captures))
                            .collect::<Vec<_>>(),
                        expected
                            .iter()
                            .map(|captures| expected_spans(captures))
                            .collect::<Vec<_>>(),
                        "{}",
                        entry.name
                    );
                }
                (
                    Expected::Binaries { binaries },
                    RunResult::Captures {
                        global: false,
                        matches,
                    },
                ) => {
                    let actual: Vec<_> = matches[0]
                        .iter()
                        .map(|capture| {
                            capture
                                .span
                                .map_or_else(Vec::new, |(start, end)| subject[start..end].to_vec())
                        })
                        .collect();
                    assert_eq!(
                        actual,
                        binaries
                            .into_iter()
                            .map(String::into_bytes)
                            .collect::<Vec<_>>(),
                        "{}",
                        entry.name
                    );
                }
                (
                    Expected::Lists { lists },
                    RunResult::Captures {
                        global: false,
                        matches,
                    },
                ) => {
                    let actual: Vec<String> = matches[0]
                        .iter()
                        .map(|capture| {
                            capture.span.map_or_else(String::new, |(start, end)| {
                                subject[start..end]
                                    .iter()
                                    .copied()
                                    .map(char::from)
                                    .collect()
                            })
                        })
                        .collect();
                    assert_eq!(actual, lists, "{}", entry.name);
                }
                _ => panic!("{} produced a different oracle result shape", entry.name),
            }
            dispatched += 1;
        }
        assert_eq!(
            dispatched, total_entries,
            "every re_oracle.toml entry must be dispatched"
        );
    }
}
