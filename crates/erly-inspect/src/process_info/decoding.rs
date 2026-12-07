//! Decoding of `process_info/1,2`, `processes/0`, and `process_flag/3`
//! RPC replies.
//!
//! Three public entry points:
//! - [`parse_process_info_reply`]: decodes the `process_info` proplist into
//!   a `ProcessInfo`. Uses atom-name dispatch for both the default-selector
//!   and explicit-items reply shapes.
//! - [`parse_processes_reply`]: decodes the `processes/0` pid list.
//! - [`parse_process_flag_save_calls_reply`]: decodes the previous
//!   `save_calls` value returned by `process_flag/3`.
//!
//! Per-item decoders are private; they are exercised through the public
//! entry points or via unit tests in `tests/decoding.rs`.
//!
//! **Unknown atom keys** (from OTP versions newer than this crate knows
//! about) are silently ignored. This gives forward-compatibility for
//! callers running against a newer peer OTP than the crate was built
//! against. The rule applies only to top-level proplist keys; nested tagged
//! shapes such as `monitors` choose typed enum variants, so unknown tags are
//! typed decode errors instead of silently discarded.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{
    Term, decode_string as etf_decode_string, describe_term, expect_atom as etf_expect_atom,
    expect_bool as etf_expect_bool, expect_list_ref as etf_expect_list_ref,
    expect_nonneg_integer as etf_expect_nonneg_integer, expect_pid as etf_expect_pid,
    expect_tuple_ref as etf_expect_tuple_ref, terms_identical,
};
use erly_symbols::{Atom, Pid};

/// Maximum `save_calls` capacity accepted and returned by OTP
/// (`erts/emulator/beam/bif.c`, `erlang:process_flag/3` spec).
const MAX_SAVE_CALLS: u16 = 10_000;

use crate::process_info::types::{
    BinaryRef, DictionaryEntry, GarbageCollection, LastCall, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessPriority,
    ProcessStatus, StackFrame, StackFrameArity, Suspending,
};
use crate::process_info::{Item, ProcessInfoError};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse the reply term from `erlang:process_info/1` or
/// `erlang:process_info/2` (list form).
///
/// Returns:
/// - `Ok(None)` when the BIF returned the atom `undefined` (dead process).
/// - `Ok(Some(info))` when the BIF returned a proplist.
/// - `Err(...)` on shape mismatch or per-item decode failure.
///
/// `form` names the OTP arity that produced the reply (see [`QueryForm`]).
/// It distinguishes the empty-list case: the default `/1` form never
/// returns a bare `[]` for a live process (it always includes `status`,
/// `links`, and the rest of the default items), so a top-level `[]` there is
/// a typed `UnexpectedReply`; the explicit `/2` list form with an empty item
/// list legitimately returns `[]`, decoding to `Ok(Some(default))`. The reply
/// term alone cannot tell the two apart, hence the explicit `form`.
///
/// `requested_items` is the slice passed to `info_items`; empty for `info`.
/// Used to identify `DictionaryKey(K)` entries by position so their values
/// land in `ProcessInfo::dictionary_keys` paired with the decoded reply key
/// (the term the node echoed back, validated as the same structural ETF
/// term via [`terms_identical`], following OTP's `eq`: exact numbers,
/// fun-table closure identity, bit contents; maps match as unordered
/// sets of identical `(key, value)` pairs).
///
/// [`QueryForm`]: crate::process_info::QueryForm
pub fn parse_process_info_reply(
    mut term: Term,
    call: &'static str,
    form: crate::process_info::QueryForm,
    requested_items: &[crate::process_info::Item],
) -> Result<Option<ProcessInfo>, ProcessInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(ProcessInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Atom(a) if a.as_str() == "undefined" => return Ok(None),
        // A bare `[]` is a legitimate empty result only for the explicit
        // `/2` list form with an empty item list (`process_info(Pid, [])`).
        // Both the default `/1` form and any non-empty `/2` request always
        // yield a non-empty reply for a live process.
        Term::Nil => match form {
            crate::process_info::QueryForm::ItemList if requested_items.is_empty() => {
                return Ok(Some(ProcessInfo::default()));
            }
            _ => {
                return Err(ProcessInfoError::UnexpectedReply {
                    call,
                    term: Box::new(term),
                });
            }
        },
        Term::List { .. } => {}
        _ => {
            return Err(ProcessInfoError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    }

    let is_unexpected_len = match &mut term {
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ProcessInfoError::UnexpectedReply {
                    call,
                    term: std::mem::replace(tail, Box::new(Term::Nil)),
                });
            }
            match form {
                crate::process_info::QueryForm::Default => elements.is_empty(),
                crate::process_info::QueryForm::ItemList => elements.len() != requested_items.len(),
            }
        }
        _ => unreachable!("already matched above"),
    };
    if is_unexpected_len {
        return Err(ProcessInfoError::UnexpectedReply {
            call,
            term: Box::new(term),
        });
    }
    let elements: Vec<Term> = match &mut term {
        Term::List { elements, .. } => std::mem::take(elements),
        _ => unreachable!("already matched above"),
    };
    let mut info = ProcessInfo::default();

    for (i, mut element) in elements.into_iter().enumerate() {
        match &mut element {
            // Every per-item result is a two-tuple (`erl_bif_info.c`
            // `process_info_aux` TUPLE2s `{key, value}` with `undefined`
            // as the value for unavailable items); a bare `undefined`
            // element only ever appears as the top-level dead-process
            // return handled above. Anything else here would silently
            // shift the positional validation below, so it is rejected.
            Term::Tuple(elems) if elems.len() == 2 => {
                let (key, value) = elems.split_at_mut(1);

                match &mut key[0] {
                    // `{atom_key, Value}` -- the common proplist entry shape.
                    Term::Atom(a) => {
                        if matches!(form, crate::process_info::QueryForm::ItemList) {
                            let expected_match = matches!(
                                requested_items.get(i),
                                Some(item)
                                    if !matches!(item, Item::DictionaryKey(_))
                                        && item.atom_name() == a.as_str()
                            );
                            if !expected_match {
                                return Err(ProcessInfoError::UnexpectedReply {
                                    call,
                                    term: Box::new(element),
                                });
                            }
                        }
                        let value = std::mem::replace(&mut value[0], Term::Nil);
                        apply_proplist_entry(&mut info, a.as_str(), value, call)?;
                    }
                    // `{{dictionary, Key}, Value}` -- the OTP wire shape for per-key
                    // dictionary queries (`process_info(Pid, [{dictionary, Key}])`).
                    // `erl_bif_info.c:852` sets `ERTS_PI_FLAG_KEY_TUPLE2` for the
                    // DictionaryKey variant; `pi_ix2arg` at `:872-880` wraps the
                    // extra arg as `{dictionary, Key}`; `process_info_aux` at `:2334`
                    // wraps the whole entry as `{{dictionary, Key}, Value}`.
                    // `erlang.erl:8403`: `{{dictionary, Key :: term()}, Value :: term()}`.
                    Term::Tuple(kt)
                        if kt.len() == 2
                            && matches!(&kt[0], Term::Atom(t) if t.as_str() == "dictionary") =>
                    {
                        // `{{dictionary, Key}, Value}` -- route to the per-key
                        // accumulator only when the corresponding requested item
                        // is a DictionaryKey whose key is the same BEAM term
                        // (`=:=` via `terms_identical`, recursively: closures
                        // by fun-table identity, `1` != `1.0`, empty list
                        // segments as `[]`, maps as unordered sets of
                        // identical pairs).
                        match (form, requested_items.get(i)) {
                            (
                                crate::process_info::QueryForm::ItemList,
                                Some(crate::process_info::Item::DictionaryKey(requested_key)),
                            ) if terms_identical(&kt[1], requested_key) => {
                                let returned_key = std::mem::replace(&mut kt[1], Term::Nil);
                                let value = std::mem::replace(&mut value[0], Term::Nil);
                                apply_dictionary_key_entry(&mut info, returned_key, value);
                            }
                            _ => {
                                return Err(ProcessInfoError::UnexpectedReply {
                                    call,
                                    term: Box::new(element),
                                });
                            }
                        }
                    }
                    _ => {
                        return Err(ProcessInfoError::UnexpectedReply {
                            call,
                            term: Box::new(element),
                        });
                    }
                }
            }
            _ => {
                return Err(ProcessInfoError::UnexpectedReply {
                    call,
                    term: Box::new(element),
                });
            }
        }
    }

    Ok(Some(info))
}

/// Parse the reply term from `erlang:processes/0`.
///
/// Returns a `Vec<Pid>` or an `UnexpectedReply` if the shape is wrong.
pub fn parse_processes_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<Pid>, ProcessInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(ProcessInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { .. } => {}
        _ => {
            return Err(ProcessInfoError::UnexpectedReply {
                call,
                term: Box::new(term),
            });
        }
    }

    let elements: Vec<Term> = match &mut term {
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ProcessInfoError::UnexpectedReply {
                    call,
                    term: std::mem::replace(tail, Box::new(Term::Nil)),
                });
            }
            std::mem::take(elements)
        }
        _ => unreachable!("already matched above"),
    };
    let mut pids = Vec::with_capacity(elements.len());
    for item in elements {
        match &item {
            // Term's custom Drop makes deeply nested ETF destruction stack-safe,
            // so Rust does not permit moving a variant field out of it.
            Term::Pid(p) => pids.push(p.clone()),
            _ => {
                return Err(ProcessInfoError::UnexpectedReply {
                    call,
                    term: Box::new(item),
                });
            }
        }
    }
    Ok(pids)
}

/// Parse the reply from `erlang:process_flag(Pid, save_calls, N)`.
///
/// OTP returns the flag's previous value -- a `non_neg_integer()`, always in
/// `0..=10000` for `save_calls` (`erlang.erl::process_flag/3` spec, lines
/// 5517-5521) -- directly, with no wrapping tuple. A `{badrpc, Reason}`
/// envelope surfaces as `Err(BadRpc)`, most notably the
/// `{'EXIT', {badarg, _}}` shape when `Pid` is not local to the executing
/// node (`erlang.erl` line 5514). Any reply that is not a non-negative
/// integer in `0..=10000` surfaces as `Err(UnexpectedReply)` -- there is no
/// per-item shape here (unlike `process_info`'s proplist), so `DecodeItem`
/// does not apply; the entire reply term either is or is not the expected
/// scalar.
///
/// Reference: `erts/preloaded/src/erlang.erl::process_flag/3` spec,
/// lines 5517-5521.
pub fn parse_process_flag_save_calls_reply(
    mut term: Term,
    call: &'static str,
) -> Result<u16, ProcessInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(ProcessInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let value = etf_expect_nonneg_integer(&term)
        .ok()
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&v| v <= MAX_SAVE_CALLS);
    value.ok_or_else(|| ProcessInfoError::UnexpectedReply {
        call,
        term: Box::new(term),
    })
}

// ---------------------------------------------------------------------------
// Proplist dispatch
// ---------------------------------------------------------------------------

/// Dispatch a `{KeyAtom, Value}` proplist entry into `ProcessInfo`.
///
/// Unknown atom keys are silently ignored for forward-compatibility with
/// newer OTP releases that may add items we do not yet know about.
pub(crate) fn apply_proplist_entry(
    info: &mut ProcessInfo,
    key: &str,
    mut value: Term,
    call: &'static str,
) -> Result<(), ProcessInfoError> {
    match key {
        "registered_name" => {
            info.registered_name = decode_registered_name(&value, call)?;
        }
        "current_function"
            // OTP returns `undefined` when `rp->current == NULL`
            // (`erl_bif_info.c:2348-2383`). The field is `Option<Mfa>`;
            // `undefined` maps to `None`. `erlang.erl:8395-8396`:
            // `{current_function, {Module, Function, Arity} | undefined}`.
            if !matches!(&value, Term::Atom(a) if a.as_str() == "undefined") => {
                info.current_function = Some(decode_mfa(&value, &Item::CurrentFunction, call)?);
            }
        "initial_call" => {
            info.initial_call = Some(decode_mfa(&value, &Item::InitialCall, call)?);
        }
        "status" => {
            info.status = Some(decode_status(&value, call)?);
        }
        "messages" => {
            info.messages = Some(take_list_elements(value, Item::Messages, call)?);
        }
        "message_queue_len" => {
            info.message_queue_len =
                Some(expect_nonneg_integer(&value, Item::MessageQueueLen, call)?);
        }
        "links" => {
            info.links = Some(decode_links(&value, call)?);
        }
        "monitors" => {
            info.monitors = Some(decode_monitors(&value, call)?);
        }
        "monitored_by" => {
            info.monitored_by = Some(decode_monitored_by(value, call)?);
        }
        "dictionary" => {
            let elems = take_list_elements(value, Item::Dictionary, call)?;
            let mut pairs = Vec::with_capacity(elems.len());
            for mut item in elems {
                let fields = match &mut item {
                    Term::Tuple(fields) if fields.len() == 2 => std::mem::take(fields),
                    other => return Err(decode_error(Item::Dictionary, other, call)),
                };
                let [key, value]: [Term; 2] = fields.try_into().expect("tuple arity checked above");
                pairs.push((key, value));
            }
            info.dictionary = Some(pairs);
        }
        "trap_exit" => {
            info.trap_exit = Some(expect_bool(&value, Item::TrapExit, call)?);
        }
        "error_handler" => {
            info.error_handler = Some(expect_atom(&value, Item::ErrorHandler, call)?);
        }
        "heap_size" => {
            info.heap_size = Some(expect_nonneg_integer(&value, Item::HeapSize, call)?);
        }
        "stack_size" => {
            info.stack_size = Some(expect_nonneg_integer(&value, Item::StackSize, call)?);
        }
        "memory" => {
            info.memory = Some(expect_nonneg_integer(&value, Item::Memory, call)?);
        }
        "garbage_collection" => {
            info.garbage_collection = Some(decode_garbage_collection(&value, call)?);
        }
        "group_leader" => {
            info.group_leader = Some(expect_pid(&value, Item::GroupLeader, call)?);
        }
        "reductions" => {
            info.reductions = Some(expect_nonneg_integer(&value, Item::Reductions, call)?);
        }
        "priority" => {
            info.priority = Some(decode_priority(&value, call)?);
        }
        "trace" => {
            info.trace = Some(expect_nonneg_integer(&value, Item::Trace, call)?);
        }
        "binary" => {
            info.binary = Some(decode_binary_refs(&value, call)?);
        }
        "sequential_trace_token" => {
            info.sequential_trace_token = Some(value);
        }
        "catchlevel" => {
            info.catchlevel = Some(expect_nonneg_u32(&value, &Item::Catchlevel, call)?);
        }
        "backtrace" => match &mut value {
            Term::Binary(bytes) => info.backtrace = Some(std::mem::take(bytes)),
            other => {
                return Err(decode_error(Item::Backtrace, other, call));
            }
        },
        "last_calls" => {
            info.last_calls = Some(decode_last_calls(&value, call)?);
        }
        "total_heap_size" => {
            info.total_heap_size = Some(expect_nonneg_integer(&value, Item::TotalHeapSize, call)?);
        }
        "suspending" => {
            info.suspending = Some(decode_suspending(&value, call)?);
        }
        "min_heap_size" => {
            info.min_heap_size = Some(expect_nonneg_integer(&value, Item::MinHeapSize, call)?);
        }
        "min_bin_vheap_size" => {
            info.min_bin_vheap_size =
                Some(expect_nonneg_integer(&value, Item::MinBinVheapSize, call)?);
        }
        "max_heap_size" => {
            info.max_heap_size = Some(decode_max_heap_size(&value, call)?);
        }
        "current_location"
            // `ERTS_PI_IX_CURRENT_LOCATION` calls the same C function as
            // `current_function` with `full_info=1` (`erl_bif_info.c:1640-1643`).
            // The `undefined` sentinel applies identically.
            if !matches!(&value, Term::Atom(a) if a.as_str() == "undefined") => {
                info.current_location = Some(decode_mfa_with_location(
                    &value,
                    &Item::CurrentLocation,
                    call,
                )?);
            }
        "current_stacktrace" => {
            let frames = expect_list(&value, Item::CurrentStacktrace, call)?;
            let mut v = Vec::with_capacity(frames.len());
            for f in frames {
                v.push(decode_stack_frame(f, call)?);
            }
            info.current_stacktrace = Some(v);
        }
        "message_queue_data" => {
            info.message_queue_data = Some(decode_message_queue_data(&value, call)?);
        }
        "garbage_collection_info" => {
            info.garbage_collection_info = Some(value);
        }
        "magic_ref" => {
            info.magic_ref = Some(take_list_elements(value, Item::MagicRef, call)?);
        }
        "fullsweep_after" => {
            info.fullsweep_after = Some(expect_nonneg_u32(&value, &Item::FullsweepAfter, call)?);
        }
        "parent" => {
            info.parent = Some(decode_optional_pid(&value, Item::Parent, call)?);
        }
        "async_dist" => {
            info.async_dist = Some(expect_bool(&value, Item::AsyncDist, call)?);
        }
        "label" => {
            info.label = Some(match &value {
                Term::Atom(a) if a.as_str() == "undefined" => None,
                _ => Some(value),
            });
        }
        "priority_messages" => {
            info.priority_messages = Some(expect_bool(&value, Item::PriorityMessages, call)?);
        }
        // Unknown atom keys: silently ignore for forward-compatibility with
        // newer OTP releases that may add process_info items this version of
        // the crate does not know about yet.
        _ => {}
    }
    Ok(())
}

/// Dispatch a `{dictionary, Key}` per-key proplist entry into
/// `ProcessInfo::dictionary_keys`.
///
/// The BIF returns `{dictionary, Value}` when the key exists, or
/// `{dictionary, undefined}` when it does not. We surface the latter as
/// `DictionaryEntry { key, value: None }`.
pub(crate) fn apply_dictionary_key_entry(info: &mut ProcessInfo, key: Term, value: Term) {
    let value = match &value {
        Term::Atom(a) if a.as_str() == "undefined" => None,
        _ => Some(value),
    };
    info.dictionary_keys.push(DictionaryEntry { key, value });
}

// ---------------------------------------------------------------------------
// Per-item decoders
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BorrowedItemContext<'a> {
    item: &'a Item,
    call: &'static str,
}

impl<'a> BorrowedItemContext<'a> {
    fn new(item: &'a Item, call: &'static str) -> Self {
        Self { item, call }
    }

    fn atom(self, term: &Term) -> Result<Atom, ProcessInfoError> {
        etf_expect_atom(term).map_err(|got| self.error(got))
    }

    fn list(self, term: &Term) -> Result<&[Term], ProcessInfoError> {
        etf_expect_list_ref(term).map_err(|got| self.error(got))
    }

    fn tuple(self, term: &Term, arity: usize) -> Result<&[Term], ProcessInfoError> {
        etf_expect_tuple_ref(term, arity).map_err(|got| self.error(got))
    }

    fn string(self, term: &Term) -> Result<String, ProcessInfoError> {
        etf_decode_string(term).map_err(|got| self.error(got))
    }

    fn nonneg_integer(self, term: &Term) -> Result<u64, ProcessInfoError> {
        etf_expect_nonneg_integer(term).map_err(|got| self.error(got))
    }

    fn nonneg_u32(self, term: &Term) -> Result<u32, ProcessInfoError> {
        let value = self.nonneg_integer(term)?;
        u32::try_from(value).map_err(|_| self.actual(term))
    }

    fn actual(self, term: &Term) -> ProcessInfoError {
        self.error(describe_term(term))
    }

    fn error(self, got: erly_etf::TermDescription) -> ProcessInfoError {
        ProcessInfoError::DecodeItem {
            call: self.call,
            item: self.item.clone(),
            got,
        }
    }
}

/// `registered_name`: atom or `[]` (unregistered).
///
/// The list-form reply wraps the value in `{registered_name, Value}`, so
/// we receive the value here. OTP returns `[]` when the process has no
/// registered name.
fn decode_registered_name(t: &Term, call: &'static str) -> Result<Option<Atom>, ProcessInfoError> {
    match t {
        Term::Nil => Ok(None),
        Term::List { elements, tail }
            if elements.is_empty() && matches!(tail.as_ref(), Term::Nil) =>
        {
            Ok(None)
        }
        Term::Atom(_) => Ok(Some(expect_atom(t, Item::RegisteredName, call)?)),
        other => Err(decode_error(Item::RegisteredName, other, call)),
    }
}

/// `{M, F, A}` basic MFA triple.
///
/// OTP's arity bound is 0..=255 (`u8`); `Mfa` carries `u32`. Values in
/// range decode without loss. An out-of-range value (> 255) would
/// indicate a non-OTP peer or corrupt data; it is accepted here (`Mfa`
/// does not truncate) and noted in the arity field as-is.
fn decode_mfa(t: &Term, item: &Item, call: &'static str) -> Result<Mfa, ProcessInfoError> {
    let context = BorrowedItemContext::new(item, call);
    let elems = context.tuple(t, 3)?;
    let module = context.atom(&elems[0])?;
    let function = context.atom(&elems[1])?;
    let arity = context.nonneg_u32(&elems[2])?;
    Ok(Mfa {
        module,
        function,
        arity,
    })
}

/// `current_stacktrace` frame: `{M, F, Arity | Args, Location}` (4-tuple)
/// or `{M, F, Arity | Args}` (3-tuple).
///
/// Per `erts/preloaded/src/erlang.erl::stack_item/0` (lines 8440-8445), the
/// third element may be either an integer arity OR a list of captured argument
/// terms (the latter for frames produced by argument-preserving raises like
/// `try ... catch`). Both variants surface through [`StackFrameArity`].
fn decode_stack_frame(t: &Term, call: &'static str) -> Result<StackFrame, ProcessInfoError> {
    let item = Item::CurrentStacktrace;
    let context = BorrowedItemContext::new(&item, call);
    match t {
        Term::Tuple(elems) if elems.len() == 3 => {
            let module = context.atom(&elems[0])?;
            let function = context.atom(&elems[1])?;
            let arity = decode_stack_frame_arity(&elems[2], call)?;
            Ok(StackFrame {
                module,
                function,
                arity,
                file: None,
                line: None,
            })
        }
        Term::Tuple(elems) if elems.len() == 4 => {
            let module = context.atom(&elems[0])?;
            let function = context.atom(&elems[1])?;
            let arity = decode_stack_frame_arity(&elems[2], call)?;
            let (file, line) = decode_location_info(&elems[3], &item, call)?;
            Ok(StackFrame {
                module,
                function,
                arity,
                file,
                line,
            })
        }
        other => Err(context.actual(other)),
    }
}

/// Decode the third slot of a stack-trace frame: integer arity or arglist.
fn decode_stack_frame_arity(
    t: &Term,
    call: &'static str,
) -> Result<StackFrameArity, ProcessInfoError> {
    match t {
        Term::SmallInteger(n) => Ok(StackFrameArity::Arity(*n)),
        Term::Integer(n) if *n >= 0 && *n <= 255 => Ok(StackFrameArity::Arity(*n as u8)),
        Term::Nil => Ok(StackFrameArity::Args(Vec::new())),
        // A truncated arglist would silently lose captured argument terms,
        // so the list must be proper.
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            Ok(StackFrameArity::Args(elements.clone()))
        }
        other => Err(decode_error(Item::CurrentStacktrace, other, call)),
    }
}

/// `{M, F, A}` or `{M, F, A, [{file, F}, {line, L}]}` location variant.
fn decode_mfa_with_location(
    t: &Term,
    item: &Item,
    call: &'static str,
) -> Result<MfaLocation, ProcessInfoError> {
    let context = BorrowedItemContext::new(item, call);
    match t {
        Term::Tuple(elems) if elems.len() == 3 => {
            let mfa = decode_mfa(t, item, call)?;
            Ok(MfaLocation {
                mfa,
                file: None,
                line: None,
            })
        }
        Term::Tuple(elems) if elems.len() == 4 => {
            let module = context.atom(&elems[0])?;
            let function = context.atom(&elems[1])?;
            let arity = context.nonneg_u32(&elems[2])?;
            let (file, line) = decode_location_info(&elems[3], item, call)?;
            Ok(MfaLocation {
                mfa: Mfa {
                    module,
                    function,
                    arity,
                },
                file,
                line,
            })
        }
        other => Err(context.actual(other)),
    }
}

/// `[{file, F}, {line, L}]` or `[]` location info.
///
/// A repeated field keeps its last value; stock OTP emits each field once.
/// Line `0` is accepted: OTP emits `{location, File, 0}` location data for
/// secondary-file instructions (verified against OTP 29.1.2 with an
/// assembled module carrying `{location,"included.erl",0}`), so rejecting
/// it would drop OTP-produced line information.
fn decode_location_info(
    t: &Term,
    item: &Item,
    call: &'static str,
) -> Result<(Option<String>, Option<u64>), ProcessInfoError> {
    let context = BorrowedItemContext::new(item, call);
    let items = context.list(t)?;
    let mut file = None;
    let mut line = None;
    for loc_item in items {
        let tup = context.tuple(loc_item, 2)?;
        let key = context.atom(&tup[0])?;
        match key.as_str() {
            "file" => {
                file = Some(context.string(&tup[1])?);
            }
            "line" => {
                line = Some(context.nonneg_integer(&tup[1])?);
            }
            _ => {} // Unknown location fields: ignored.
        }
    }
    Ok((file, line))
}

/// `status` atom -> `ProcessStatus`.
fn decode_status(t: &Term, call: &'static str) -> Result<ProcessStatus, ProcessInfoError> {
    let a = expect_atom(t, Item::Status, call)?;
    match a.as_str() {
        "exiting" => Ok(ProcessStatus::Exiting),
        "garbage_collecting" => Ok(ProcessStatus::GarbageCollecting),
        "waiting" => Ok(ProcessStatus::Waiting),
        "running" => Ok(ProcessStatus::Running),
        "runnable" => Ok(ProcessStatus::Runnable),
        "suspended" => Ok(ProcessStatus::Suspended),
        _ => Err(decode_error(Item::Status, t, call)),
    }
}

/// `priority` atom -> `ProcessPriority`.
fn decode_priority(t: &Term, call: &'static str) -> Result<ProcessPriority, ProcessInfoError> {
    let a = expect_atom(t, Item::Priority, call)?;
    match a.as_str() {
        "low" => Ok(ProcessPriority::Low),
        "normal" => Ok(ProcessPriority::Normal),
        "high" => Ok(ProcessPriority::High),
        "max" => Ok(ProcessPriority::Max),
        _ => Err(decode_error(Item::Priority, t, call)),
    }
}

/// `links`: `[Pid | Port]`.
fn decode_links(t: &Term, call: &'static str) -> Result<Vec<LinkTarget>, ProcessInfoError> {
    let elems = expect_list(t, Item::Links, call)?;
    let mut out = Vec::with_capacity(elems.len());
    for e in elems {
        match e {
            // Term's custom Drop makes deeply nested ETF destruction
            // stack-safe, so safe Rust cannot move identity fields out.
            Term::Pid(p) => out.push(LinkTarget::Pid(p.clone())),
            Term::Port(p) => out.push(LinkTarget::Port(p.clone())),
            other => return Err(decode_error(Item::Links, other, call)),
        }
    }
    Ok(out)
}

/// `monitors`: `[{process | port, Pid | {Name, Node}}]`.
fn decode_monitors(t: &Term, call: &'static str) -> Result<Vec<MonitorTarget>, ProcessInfoError> {
    let elems = expect_list(t, Item::Monitors, call)?;
    let mut out = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple(e, 2, Item::Monitors, call)?;
        let tag = expect_atom(&tup[0], Item::Monitors, call)?;
        match tag.as_str() {
            "process" => {
                let target = match &tup[1] {
                    // The enclosing Term's custom Drop requires cloning
                    // identity fields.
                    Term::Pid(p) => MonitorTarget::Process(p.clone()),
                    Term::Tuple(t) if t.len() == 2 => {
                        let name = expect_atom(&t[0], Item::Monitors, call)?;
                        let node = expect_atom(&t[1], Item::Monitors, call)?;
                        MonitorTarget::ProcessName { name, node }
                    }
                    other => return Err(decode_error(Item::Monitors, other, call)),
                };
                out.push(target);
            }
            "port" => {
                let target = match &tup[1] {
                    // The enclosing Term's custom Drop requires cloning
                    // identity fields.
                    Term::Port(p) => MonitorTarget::Port(p.clone()),
                    Term::Tuple(t) if t.len() == 2 => {
                        let name = expect_atom(&t[0], Item::Monitors, call)?;
                        let node = expect_atom(&t[1], Item::Monitors, call)?;
                        MonitorTarget::PortName { name, node }
                    }
                    other => return Err(decode_error(Item::Monitors, other, call)),
                };
                out.push(target);
            }
            "time_offset" => {
                // `{time_offset, Atom}` -- emitted for `ERTS_MON_TYPE_TIME_OFFSET`
                // monitors (`erl_bif_info.c:1830-1838`). Current OTP emits
                // `{time_offset, clock_service}`; the atom payload is captured
                // as-is rather than matched literally so future variants are
                // preserved. Note: the OTP type spec at `erlang.erl:8420-8422`
                // lists only `process | port` -- that spec is incomplete.
                let payload = expect_atom(&tup[1], Item::Monitors, call)?;
                out.push(MonitorTarget::TimeOffset(payload));
            }
            _ => {
                // Unknown monitor type tag. Per `CONTRIBUTING.md` (no fabrication /
                // ("no silent OTP-version drift"), fail loud rather than dropping
                // the entry: the tag is the discriminant, so swallowing it would
                // hide a new OTP-side variant. `Item::Monitors` plus the tag term
                // is enough for an operator to grep `lib/erts` for the
                // unrecognised atom.
                return Err(decode_error(Item::Monitors, &tup[0], call));
            }
        }
    }
    Ok(out)
}

/// `monitored_by`: `[Pid | Port | NifResource]`.
fn decode_monitored_by(term: Term, call: &'static str) -> Result<Vec<MonitorBy>, ProcessInfoError> {
    let elems = take_list_elements(term, Item::MonitoredBy, call)?;
    let mut out = Vec::with_capacity(elems.len());
    for element in elems {
        // Term's custom Drop prevents moving nested identity fields in safe
        // Rust. Opaque terms can still move whole into the result.
        if let Term::Pid(pid) = &element {
            out.push(MonitorBy::Pid(pid.clone()));
        } else if let Term::Port(port) = &element {
            out.push(MonitorBy::Port(port.clone()));
        } else {
            out.push(MonitorBy::Other(element));
        }
    }
    Ok(out)
}

/// `garbage_collection`: `[{atom(), Term}]` proplist.
fn decode_garbage_collection(
    t: &Term,
    call: &'static str,
) -> Result<GarbageCollection, ProcessInfoError> {
    let elems = expect_list(t, Item::GarbageCollection, call)?;
    let mut gc = GarbageCollection::default();
    for e in elems {
        let tup = expect_tuple(e, 2, Item::GarbageCollection, call)?;
        let k = expect_atom(&tup[0], Item::GarbageCollection, call)?;
        let v = &tup[1];
        match k.as_str() {
            "minor_gcs" => {
                gc.minor_gcs = Some(expect_nonneg_integer(v, Item::GarbageCollection, call)?);
            }
            "fullsweep_after" => {
                gc.fullsweep_after = Some(expect_nonneg_integer(v, Item::GarbageCollection, call)?);
            }
            "min_heap_size" => {
                gc.min_heap_size = Some(expect_nonneg_integer(v, Item::GarbageCollection, call)?);
            }
            "min_bin_vheap_size" => {
                gc.min_bin_vheap_size =
                    Some(expect_nonneg_integer(v, Item::GarbageCollection, call)?);
            }
            "max_heap_size" => {
                // max_heap_size is a map; preserve as raw Term to avoid duplicating
                // the max-heap-size map schema here. `erl_bif_info.c:2072-2091`
                // uses `erts_max_heap_size_map()` unconditionally for the GC
                // proplist sub-key; all supported OTP versions return a map here.
                // A non-map value is a malformed reply, not an opaque term to
                // carry through.
                if matches!(v, Term::Map(_)) {
                    gc.max_heap_size = Some(v.clone());
                } else {
                    return Err(decode_error(Item::GarbageCollection, v, call));
                }
            }
            _ => {
                gc.extra.push((k, v.clone()));
            }
        }
    }
    Ok(gc)
}

/// `binary`: `[{Id, Size, RefCount}]`.
fn decode_binary_refs(t: &Term, call: &'static str) -> Result<Vec<BinaryRef>, ProcessInfoError> {
    let elems = expect_list(t, Item::Binary, call)?;
    let mut out = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple(e, 3, Item::Binary, call)?;
        let id = expect_nonneg_integer(&tup[0], Item::Binary, call)?;
        let size = expect_nonneg_integer(&tup[1], Item::Binary, call)?;
        let ref_count = expect_nonneg_integer(&tup[2], Item::Binary, call)?;
        out.push(BinaryRef {
            id,
            size,
            ref_count,
        });
    }
    Ok(out)
}

/// `last_calls`: `false | [send | receive | timeout | {M, F, A}]`.
///
/// OTP emits the bare atoms `send`, `receive`, and `timeout` for the
/// built-in pseudo-operations alongside `{M, F, A}` tuples for ordinary
/// calls. See `erl_bif_info.c` lines 2216-2221. The `mfa()` spec in
/// `erlang.erl` is incomplete.
fn decode_last_calls(t: &Term, call: &'static str) -> Result<LastCalls, ProcessInfoError> {
    match t {
        Term::Atom(a) if a.as_str() == "false" => Ok(LastCalls::Disabled),
        _ => {
            let frames = expect_list(t, Item::LastCalls, call)?;
            let mut v = Vec::with_capacity(frames.len());
            for f in frames {
                let entry = match f {
                    Term::Atom(a) if a.as_str() == "send" => LastCall::Send,
                    Term::Atom(a) if a.as_str() == "receive" => LastCall::Receive,
                    Term::Atom(a) if a.as_str() == "timeout" => LastCall::Timeout,
                    _ => LastCall::Mfa(decode_mfa(f, &Item::LastCalls, call)?),
                };
                v.push(entry);
            }
            Ok(LastCalls::Enabled(v))
        }
    }
}

/// `suspending`: `[{Pid, ActiveCount, OutstandingCount}]`.
fn decode_suspending(t: &Term, call: &'static str) -> Result<Vec<Suspending>, ProcessInfoError> {
    let elems = expect_list(t, Item::Suspending, call)?;
    let mut out = Vec::with_capacity(elems.len());
    for e in elems {
        let tup = expect_tuple(e, 3, Item::Suspending, call)?;
        let pid = expect_pid(&tup[0], Item::Suspending, call)?;
        let active = expect_nonneg_integer(&tup[1], Item::Suspending, call)?;
        let outstanding = expect_nonneg_integer(&tup[2], Item::Suspending, call)?;
        out.push(Suspending {
            pid,
            active,
            outstanding,
        });
    }
    Ok(out)
}

/// `max_heap_size`: `#{size => N, kill => bool, error_logger => bool,
///   include_shared_binaries => bool}`.
///
/// OTP constructs this reply map with exactly these four keys
/// (`erts_max_heap_size_map()`, `erts/emulator/beam/erl_gc.c:3804-3820`), so
/// absent keys do not occur in stock replies; a caller-built `Term::Map`
/// that omits a key decodes to that key's zero default, and a repeated known
/// key keeps its last value. ETF decoding never produces duplicate map keys,
/// so both policies only define direct-Term calls.
fn decode_max_heap_size(t: &Term, call: &'static str) -> Result<MaxHeapSize, ProcessInfoError> {
    let pairs = match t {
        Term::Map(pairs) => pairs,
        other => return Err(decode_error(Item::MaxHeapSize, other, call)),
    };
    let mut size = 0u64;
    let mut kill = false;
    let mut error_logger = false;
    let mut include_shared_binaries = false;
    for (k, v) in pairs {
        let key = match k {
            Term::Atom(atom) => atom.as_str(),
            _ => continue, // Unknown key shape; skip.
        };
        match key {
            "size" => {
                size = expect_nonneg_integer(v, Item::MaxHeapSize, call)?;
            }
            "kill" => {
                kill = expect_bool(v, Item::MaxHeapSize, call)?;
            }
            "error_logger" => {
                error_logger = expect_bool(v, Item::MaxHeapSize, call)?;
            }
            "include_shared_binaries" => {
                include_shared_binaries = expect_bool(v, Item::MaxHeapSize, call)?;
            }
            _ => {} // Forward-compat: ignore unknown map keys.
        }
    }
    Ok(MaxHeapSize {
        size,
        kill,
        error_logger,
        include_shared_binaries,
    })
}

/// `message_queue_data`: `off_heap | on_heap`.
fn decode_message_queue_data(
    t: &Term,
    call: &'static str,
) -> Result<MessageQueueData, ProcessInfoError> {
    let a = expect_atom(t, Item::MessageQueueData, call)?;
    match a.as_str() {
        "off_heap" => Ok(MessageQueueData::OffHeap),
        "on_heap" => Ok(MessageQueueData::OnHeap),
        _ => Err(decode_error(Item::MessageQueueData, t, call)),
    }
}

/// `parent`: `Pid | undefined`. Returns `Option<Pid>` where `None` = BIF
/// returned `undefined`.
fn decode_optional_pid(
    t: &Term,
    item: Item,
    call: &'static str,
) -> Result<Option<Pid>, ProcessInfoError> {
    match t {
        Term::Atom(a) if a.as_str() == "undefined" => Ok(None),
        Term::Pid(p) => Ok(Some(p.clone())),
        other => Err(decode_error(item, other, call)),
    }
}

// ---------------------------------------------------------------------------
// Primitive helpers
// ---------------------------------------------------------------------------

/// Expect the term to be an `Atom` and return it, or produce a `DecodeItem`.
fn expect_atom(t: &Term, item: Item, call: &'static str) -> Result<Atom, ProcessInfoError> {
    etf_expect_atom(t).map_err(|got| ProcessInfoError::DecodeItem { call, item, got })
}

/// Expect the term to be `true` or `false` atom.
fn expect_bool(t: &Term, item: Item, call: &'static str) -> Result<bool, ProcessInfoError> {
    etf_expect_bool(t).map_err(|got| ProcessInfoError::DecodeItem { call, item, got })
}

/// Expect a non-negative integer (SmallInteger, Integer, or BigInt).
///
/// Handles all three integer variants including `BigInt`. Fields like
/// reductions, heap_size, and message_queue_len can legitimately exceed
/// `i32::MAX` on real nodes under high load.
pub(crate) fn expect_nonneg_integer(
    t: &Term,
    item: Item,
    call: &'static str,
) -> Result<u64, ProcessInfoError> {
    etf_expect_nonneg_integer(t).map_err(|got| ProcessInfoError::DecodeItem { call, item, got })
}

/// Expect a non-negative integer that fits in `u32`. Surfaces a typed
/// decode error if the value exceeds `u32::MAX`, never silently truncates.
///
/// Borrows item context and materializes it only for a typed decode error.
fn expect_nonneg_u32(t: &Term, item: &Item, call: &'static str) -> Result<u32, ProcessInfoError> {
    BorrowedItemContext::new(item, call).nonneg_u32(t)
}

/// Expect a list and return a slice of its elements.
fn expect_list<'a>(
    t: &'a Term,
    item: Item,
    call: &'static str,
) -> Result<&'a [Term], ProcessInfoError> {
    etf_expect_list_ref(t).map_err(|got| ProcessInfoError::DecodeItem { call, item, got })
}

/// Consume a proper list term and return its existing element allocation.
fn take_list_elements(
    mut term: Term,
    item: Item,
    call: &'static str,
) -> Result<Vec<Term>, ProcessInfoError> {
    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            Ok(std::mem::take(elements))
        }
        other => Err(decode_error(item, other, call)),
    }
}

/// Expect a tuple of a specific arity and return a slice of its elements.
fn expect_tuple<'a>(
    t: &'a Term,
    arity: usize,
    item: Item,
    call: &'static str,
) -> Result<&'a [Term], ProcessInfoError> {
    etf_expect_tuple_ref(t, arity).map_err(|got| ProcessInfoError::DecodeItem { call, item, got })
}

/// Expect a `Pid` term.
fn expect_pid(t: &Term, item: Item, call: &'static str) -> Result<Pid, ProcessInfoError> {
    etf_expect_pid(t).map_err(|got| ProcessInfoError::DecodeItem { call, item, got })
}

/// Produce a `DecodeItem` error from the actual term shape.
fn decode_error(item: Item, actual: &Term, call: &'static str) -> ProcessInfoError {
    ProcessInfoError::DecodeItem {
        call,
        item,
        got: describe_term(actual),
    }
}
