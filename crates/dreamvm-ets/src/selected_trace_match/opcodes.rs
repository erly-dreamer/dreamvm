//! Selected trace match-spec opcodes: the call catalog and the scope rules that admit each call.

use dreamvm_bif_traits::TraceMatchSpecTarget;

// @generated-imports
use super::SelectedTraceExpressionScope;
use super::program::SourceNodeId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedTracePatternOpcode {
    Wildcard,
    Bind(u32),
    Literal,
    Tuple,
    Cons,
    MapSubset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedTraceExpressionOpcode {
    MatchedObject,
    AllVariables,
    Variable(u32),
    Literal,
    TupleConstructor { tuple: SourceNodeId },
    Cons,
    MapConstructor,
    Call(SelectedTraceCallOpcode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedTraceCallOpcode {
    Constant,
    Element,
    Add,
    Subtract,
    Multiply,
    FloatDivide,
    IntegerDivide,
    Remainder,
    UnaryPlus,
    UnaryMinus,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    BitShiftLeft,
    BitShiftRight,
    Absolute,
    Float,
    Round,
    Truncate,
    Ceiling,
    Floor,
    Head,
    Tail,
    Length,
    Size,
    TupleSize,
    ByteSize,
    BitSize,
    MapSize,
    MapGet,
    NodeSelf,
    Node,
    SelfPid,
    Minimum,
    Maximum,
    BinaryPart2,
    BinaryPart3,
    AndAlso,
    OrElse,
    Equal,
    NotEqual,
    ExactEqual,
    ExactNotEqual,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    IsInteger,
    IsIntegerRange,
    IsAtom,
    IsBitstring,
    IsFloat,
    IsList,
    IsTuple,
    IsBinary,
    IsPid,
    IsNumber,
    IsReference,
    IsPort,
    IsFunction,
    IsFunctionArity,
    IsRecord,
    IsMap,
    IsMapKey,
    IsBoolean,
    Not,
    And,
    Or,
    Xor,
    GetTraceControlWord,
    SetTraceControlWord,
    Message,
    IsSequentialTrace,
    SetSequentialTraceToken,
    GetSequentialTraceToken,
    ReturnTrace,
    ExceptionTrace,
    Display,
    Silent,
    EnableTrace,
    EnableTraceFor,
    DisableTrace,
    DisableTraceFor,
    Trace,
    TraceFor,
    Caller,
    CallerLine,
    CurrentStacktrace,
    ProcessDump,
}

impl SelectedTraceCallOpcode {
    /// Return the canonical operator spelling selected by the validated catalog.
    #[must_use]
    pub const fn operator_name(self) -> &'static str {
        match self {
            Self::Constant => "const",
            Self::Element => "element",
            Self::Add => "+",
            Self::Subtract => "-",
            Self::Multiply => "*",
            Self::FloatDivide => "/",
            Self::IntegerDivide => "div",
            Self::Remainder => "rem",
            Self::UnaryPlus => "+",
            Self::UnaryMinus => "-",
            Self::BitAnd => "band",
            Self::BitOr => "bor",
            Self::BitXor => "bxor",
            Self::BitNot => "bnot",
            Self::BitShiftLeft => "bsl",
            Self::BitShiftRight => "bsr",
            Self::Absolute => "abs",
            Self::Float => "float",
            Self::Round => "round",
            Self::Truncate => "trunc",
            Self::Ceiling => "ceil",
            Self::Floor => "floor",
            Self::Head => "hd",
            Self::Tail => "tl",
            Self::Length => "length",
            Self::Size => "size",
            Self::TupleSize => "tuple_size",
            Self::ByteSize => "byte_size",
            Self::BitSize => "bit_size",
            Self::MapSize => "map_size",
            Self::MapGet => "map_get",
            Self::NodeSelf => "node",
            Self::Node => "node",
            Self::SelfPid => "self",
            Self::Minimum => "min",
            Self::Maximum => "max",
            Self::BinaryPart2 => "binary_part",
            Self::BinaryPart3 => "binary_part",
            Self::AndAlso => "andalso",
            Self::OrElse => "orelse",
            Self::Equal => "==",
            Self::NotEqual => "/=",
            Self::ExactEqual => "=:=",
            Self::ExactNotEqual => "=/=",
            Self::Less => "<",
            Self::Greater => ">",
            Self::LessEqual => "=<",
            Self::GreaterEqual => ">=",
            Self::IsInteger => "is_integer",
            Self::IsIntegerRange => "is_integer",
            Self::IsAtom => "is_atom",
            Self::IsBitstring => "is_bitstring",
            Self::IsFloat => "is_float",
            Self::IsList => "is_list",
            Self::IsTuple => "is_tuple",
            Self::IsBinary => "is_binary",
            Self::IsPid => "is_pid",
            Self::IsNumber => "is_number",
            Self::IsReference => "is_reference",
            Self::IsPort => "is_port",
            Self::IsFunction => "is_function",
            Self::IsFunctionArity => "is_function",
            Self::IsRecord => "is_record",
            Self::IsMap => "is_map",
            Self::IsMapKey => "is_map_key",
            Self::IsBoolean => "is_boolean",
            Self::Not => "not",
            Self::And => "and",
            Self::Or => "or",
            Self::Xor => "xor",
            Self::GetTraceControlWord => "get_tcw",
            Self::SetTraceControlWord => "set_tcw",
            Self::Message => "message",
            Self::IsSequentialTrace => "is_seq_trace",
            Self::SetSequentialTraceToken => "set_seq_token",
            Self::GetSequentialTraceToken => "get_seq_token",
            Self::ReturnTrace => "return_trace",
            Self::ExceptionTrace => "exception_trace",
            Self::Display => "display",
            Self::Silent => "silent",
            Self::EnableTrace => "enable_trace",
            Self::EnableTraceFor => "enable_trace",
            Self::DisableTrace => "disable_trace",
            Self::DisableTraceFor => "disable_trace",
            Self::Trace => "trace",
            Self::TraceFor => "trace",
            Self::Caller => "caller",
            Self::CallerLine => "caller_line",
            Self::CurrentStacktrace => "current_stacktrace",
            Self::ProcessDump => "process_dump",
        }
    }
}

pub(crate) fn selected_trace_call_opcode(
    operator: &str,
    argument_count: usize,
    target: TraceMatchSpecTarget,
) -> Option<SelectedTraceCallOpcode> {
    use SelectedTraceCallOpcode as Opcode;

    let opcode = match (operator, argument_count) {
        ("const", 1) => Opcode::Constant,
        ("element", 2) => Opcode::Element,
        ("+", 2) => Opcode::Add,
        ("-", 2) => Opcode::Subtract,
        ("*", 2) => Opcode::Multiply,
        ("/", 2) => Opcode::FloatDivide,
        ("div", 2) => Opcode::IntegerDivide,
        ("rem", 2) => Opcode::Remainder,
        ("+", 1) => Opcode::UnaryPlus,
        ("-", 1) => Opcode::UnaryMinus,
        ("band", 2) => Opcode::BitAnd,
        ("bor", 2) => Opcode::BitOr,
        ("bxor", 2) => Opcode::BitXor,
        ("bnot", 1) => Opcode::BitNot,
        ("bsl", 2) => Opcode::BitShiftLeft,
        ("bsr", 2) => Opcode::BitShiftRight,
        ("abs", 1) => Opcode::Absolute,
        ("float", 1) => Opcode::Float,
        ("round", 1) => Opcode::Round,
        ("trunc", 1) => Opcode::Truncate,
        ("ceil", 1) => Opcode::Ceiling,
        ("floor", 1) => Opcode::Floor,
        ("hd", 1) => Opcode::Head,
        ("tl", 1) => Opcode::Tail,
        ("length", 1) => Opcode::Length,
        ("size", 1) => Opcode::Size,
        ("tuple_size", 1) => Opcode::TupleSize,
        ("byte_size", 1) => Opcode::ByteSize,
        ("bit_size", 1) => Opcode::BitSize,
        ("map_size", 1) => Opcode::MapSize,
        ("map_get", 2) => Opcode::MapGet,
        ("node", 0) => Opcode::NodeSelf,
        ("node", 1) => Opcode::Node,
        ("self", 0) => Opcode::SelfPid,
        ("min", 2) => Opcode::Minimum,
        ("max", 2) => Opcode::Maximum,
        ("binary_part", 2) => Opcode::BinaryPart2,
        ("binary_part", 3) => Opcode::BinaryPart3,
        ("andalso" | "andthen", count) if count >= 1 => Opcode::AndAlso,
        ("orelse", count) if count >= 1 => Opcode::OrElse,
        ("==", 2) => Opcode::Equal,
        ("/=", 2) => Opcode::NotEqual,
        ("=:=", 2) => Opcode::ExactEqual,
        ("=/=", 2) => Opcode::ExactNotEqual,
        ("<", 2) => Opcode::Less,
        (">", 2) => Opcode::Greater,
        ("=<", 2) => Opcode::LessEqual,
        (">=", 2) => Opcode::GreaterEqual,
        ("is_integer", 1) => Opcode::IsInteger,
        ("is_integer", 3) => Opcode::IsIntegerRange,
        ("is_atom", 1) => Opcode::IsAtom,
        ("is_bitstring", 1) => Opcode::IsBitstring,
        ("is_float", 1) => Opcode::IsFloat,
        ("is_list", 1) => Opcode::IsList,
        ("is_tuple", 1) => Opcode::IsTuple,
        ("is_binary", 1) => Opcode::IsBinary,
        ("is_pid", 1) => Opcode::IsPid,
        ("is_number", 1) => Opcode::IsNumber,
        ("is_reference", 1) => Opcode::IsReference,
        ("is_port", 1) => Opcode::IsPort,
        ("is_function", 1) => Opcode::IsFunction,
        ("is_function", 2) => Opcode::IsFunctionArity,
        ("is_record", 3) => Opcode::IsRecord,
        ("is_map", 1) => Opcode::IsMap,
        ("is_map_key", 2) => Opcode::IsMapKey,
        ("is_boolean", 1) => Opcode::IsBoolean,
        ("not", 1) => Opcode::Not,
        ("and", count) if count >= 1 => Opcode::And,
        ("or", count) if count >= 1 => Opcode::Or,
        ("xor", 2) => Opcode::Xor,
        ("get_tcw", 0) => Opcode::GetTraceControlWord,
        ("set_tcw", 1) => Opcode::SetTraceControlWord,
        ("message", 1) => Opcode::Message,
        ("is_seq_trace", 0)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::IsSequentialTrace
        }
        ("set_seq_token", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::SetSequentialTraceToken
        }
        ("get_seq_token", 0)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::GetSequentialTraceToken
        }
        ("return_trace", 0) => Opcode::ReturnTrace,
        ("exception_trace", 0) => Opcode::ExceptionTrace,
        ("display", 1) => Opcode::Display,
        ("silent", 1)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::Silent
        }
        ("enable_trace", 1)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::EnableTrace
        }
        ("enable_trace", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::EnableTraceFor
        }
        ("disable_trace", 1)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::DisableTrace
        }
        ("disable_trace", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::DisableTraceFor
        }
        ("trace", 2)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::Trace
        }
        ("trace", 3)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::TraceFor
        }
        ("caller", 0) if target == TraceMatchSpecTarget::Call => Opcode::Caller,
        ("caller_line", 0) if target == TraceMatchSpecTarget::Call => Opcode::CallerLine,
        ("current_stacktrace", 0 | 1) if target == TraceMatchSpecTarget::Call => {
            Opcode::CurrentStacktrace
        }
        ("process_dump", 0)
            if matches!(
                target,
                TraceMatchSpecTarget::Call | TraceMatchSpecTarget::Send
            ) =>
        {
            Opcode::ProcessDump
        }
        _ => return None,
    };
    Some(opcode)
}

pub(crate) fn selected_trace_call_allowed_in_scope(
    opcode: SelectedTraceCallOpcode,
    scope: SelectedTraceExpressionScope,
) -> bool {
    scope == SelectedTraceExpressionScope::Body
        || !matches!(
            opcode,
            SelectedTraceCallOpcode::Message
                | SelectedTraceCallOpcode::SetTraceControlWord
                | SelectedTraceCallOpcode::SetSequentialTraceToken
                | SelectedTraceCallOpcode::GetSequentialTraceToken
                | SelectedTraceCallOpcode::ReturnTrace
                | SelectedTraceCallOpcode::ExceptionTrace
                | SelectedTraceCallOpcode::Display
                | SelectedTraceCallOpcode::Silent
                | SelectedTraceCallOpcode::EnableTrace
                | SelectedTraceCallOpcode::EnableTraceFor
                | SelectedTraceCallOpcode::DisableTrace
                | SelectedTraceCallOpcode::DisableTraceFor
                | SelectedTraceCallOpcode::Trace
                | SelectedTraceCallOpcode::TraceFor
                | SelectedTraceCallOpcode::Caller
                | SelectedTraceCallOpcode::CallerLine
                | SelectedTraceCallOpcode::CurrentStacktrace
                | SelectedTraceCallOpcode::ProcessDump
        )
}

// erl_db_util.c guard_tab marks TCW as DBIF_TRACE only; its special
// trace forms use check_trace. The remaining shared catalog is DBIF_ALL.
pub(crate) fn selected_table_call_allowed(opcode: SelectedTraceCallOpcode) -> bool {
    selected_trace_call_allowed_in_scope(opcode, SelectedTraceExpressionScope::Guard)
        && !matches!(
            opcode,
            SelectedTraceCallOpcode::GetTraceControlWord
                | SelectedTraceCallOpcode::IsSequentialTrace
        )
}
