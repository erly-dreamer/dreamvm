//! The compiled `case` decision tree.
//!
//! Gleam compiles every `case` expression into a decision tree by the
//! algorithm in `compiler-core/src/exhaustiveness.rs`, and a
//! cross-module-inlinable function carries its trees along in the cache so
//! the inlining module does not have to recompile them. These types mirror
//! that tree exactly; erly decodes them for completeness of the wire format
//! rather than because a consumer is expected to walk them.
//!
//! Only reachable through [`crate::inline::InlinableFunction`].

use serde::{Deserialize, Serialize};

use crate::bigint::BigInt;
use crate::bits::BitSeq;
use crate::types::{Endianness, FloatValue, IntOperator, SrcSpan, Type};

/// A compiled `case` expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledCase {
    /// The decision tree.
    pub tree: Decision,
    /// The variables holding the `case` subjects.
    pub subject_variables: Vec<Variable>,
}

/// A variable in the decision tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    /// Compiler-assigned id, unique within the tree.
    pub id: u64,
    /// The variable's type.
    pub type_: Type,
}

/// A node of the decision tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// Run a clause body.
    Run {
        /// The body to run.
        body: Body,
    },
    /// Evaluate a clause guard and branch on it.
    Guard {
        /// Index of the guard expression.
        guard: u64,
        /// Body to run when the guard holds.
        if_true: Body,
        /// Where to go when it does not.
        if_false: Box<Decision>,
    },
    /// Inspect a variable and branch on what it is.
    Switch {
        /// The variable to inspect.
        var: Variable,
        /// Checks and their branches, in order.
        choices: Vec<(RuntimeCheck, Decision)>,
        /// Branch taken when no choice matched.
        fallback: Box<Decision>,
        /// What the fallback branch implies about the value.
        fallback_check: Box<FallbackCheck>,
    },
    /// No clause matches; the match is non-exhaustive.
    Fail,
}

/// A clause body plus the bindings that reach it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Body {
    /// Names bound on the way to this body.
    pub bindings: Vec<(String, BoundValue)>,
    /// Index of the clause in the `case` expression.
    pub clause_index: u64,
}

/// What a pattern binding is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BoundValue {
    /// Another tree variable.
    Variable(Variable),
    /// A string literal.
    LiteralString(String),
    /// An integer literal.
    LiteralInt(BigInt),
    /// A float literal, as written.
    LiteralFloat(String),
    /// A slice read out of a bit array.
    BitArraySlice {
        /// The bit array being read.
        bit_array: Variable,
        /// The read to perform.
        read_action: ReadAction,
    },
    /// `let a = subject.slice(N)` -- a prefix slice of a string.
    StringSlice {
        /// The string being sliced.
        subject: Variable,
        /// The known prefix.
        prefix: String,
    },
}

/// A runtime test on a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeCheck {
    /// Equals an integer.
    Int {
        /// The value to compare against.
        int_value: BigInt,
    },
    /// Equals a float.
    Float {
        /// The value to compare against.
        float_value: FloatValue,
    },
    /// Equals a string.
    String {
        /// The value to compare against.
        value: String,
    },
    /// Starts with a string.
    StringPrefix {
        /// The prefix.
        prefix: String,
        /// Variable bound to the remainder.
        rest: Variable,
    },
    /// Is a tuple of a given size.
    Tuple {
        /// Number of elements.
        size: u64,
        /// Variables bound to the elements.
        elements: Vec<Variable>,
    },
    /// Satisfies a bit-array test.
    BitArray {
        /// The test to run.
        test: BitArrayTest,
    },
    /// Is a given constructor of a custom type.
    Variant {
        /// How the variant is referred to.
        match_: VariantMatch,
        /// Constructor index.
        index: u64,
        /// Field labels, keyed by position.
        labels: Vec<(u64, String)>,
        /// Variables bound to the fields.
        fields: Vec<Variable>,
    },
    /// Is a non-empty list.
    NonEmptyList {
        /// Variable bound to the head.
        first: Variable,
        /// Variable bound to the tail.
        rest: Variable,
    },
    /// Is the empty list.
    EmptyList,
}

/// How a constructor is named in a variant check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VariantMatch {
    /// The pattern names the constructor.
    ExplicitlyMatchedOn {
        /// The locally used name, including any alias.
        used_name: String,
        /// Constructor name.
        name: String,
        /// Qualifying module, when qualified.
        module: Option<String>,
    },
    /// The constructor is only reached by elimination.
    NeverExplicitlyMatchedOn {
        /// Constructor name.
        name: String,
    },
}

/// What the fallback branch of a switch implies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FallbackCheck {
    /// The value's domain is unbounded, so the fallback is a true catch-all.
    InfiniteCatchAll,
    /// The fallback corresponds to exactly one remaining check.
    RuntimeCheck {
        /// The remaining check. Boxed to keep this enum small;
        /// `serde` treats `Box<T>` as `T`, so the wire shape is
        /// unchanged.
        check: Box<RuntimeCheck>,
    },
    /// The fallback covers several remaining checks.
    CatchAll {
        /// The checks it subsumes.
        ignored_checks: Vec<RuntimeCheck>,
    },
}

/// A test applied to a bit array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BitArrayTest {
    /// The bit array is long enough.
    Size(SizeTest),
    /// A segment matches a literal.
    Match(MatchTest),
    /// The remainder is a whole number of bytes.
    CatchAllIsBytes {
        /// Bits consumed so far.
        size_so_far: Offset,
    },
    /// A computed segment size is not negative.
    ReadSizeIsNotNegative {
        /// The size expression.
        size: ReadSize,
    },
    /// A float segment is finite.
    SegmentIsFiniteFloat {
        /// The read that produces the float.
        read_action: ReadAction,
    },
}

/// A length comparison on a bit array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeTest {
    /// The comparison to apply.
    pub operator: SizeOperator,
    /// The size to compare against.
    pub size: Offset,
}

/// Comparison used by a [`SizeTest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeOperator {
    /// At least this many bits.
    GreaterEqual,
    /// Exactly this many bits.
    Equal,
}

/// A literal-match test on a bit-array segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchTest {
    /// The value the segment must equal.
    pub value: BitArrayMatchedValue,
    /// The read that produces the segment.
    pub read_action: ReadAction,
}

/// A value a bit-array segment pattern matches against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BitArrayMatchedValue {
    /// A float literal, as written.
    LiteralFloat(String),
    /// An integer literal, with its bit pattern where one could be computed.
    LiteralInt {
        /// The value.
        value: BigInt,
        /// Span of the literal.
        location: SrcSpan,
        /// The bits, or why they could not be computed.
        bits: Result<BitSeq, IntToBitsError>,
    },
    /// A string literal, with the bytes it encodes to.
    LiteralString {
        /// The string.
        value: String,
        /// The encoding the segment declares.
        encoding: StringEncoding,
        /// The encoded bytes.
        bytes: Vec<u8>,
    },
    /// A name bound to the segment.
    Variable(String),
    /// A `_name` discard.
    Discard(String),
    /// `value as name`.
    Assign {
        /// The bound name.
        name: String,
        /// The pattern it names.
        value: Box<BitArrayMatchedValue>,
    },
}

/// Why an integer literal could not be turned into a bit pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IntToBitsError {
    /// The value does not fit the declared size.
    Unrepresentable {
        /// The declared size in bits.
        size: u32,
    },
    /// The declared size is beyond what the compiler will materialise.
    ExceedsMaximumSize,
    /// The size is not a compile-time constant.
    NonConstantSize,
}

/// Text encoding declared on a bit-array string segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StringEncoding {
    /// `:utf8`.
    Utf8,
    /// `:utf16`.
    Utf16,
    /// `:utf32`.
    Utf32,
}

/// A read from a bit array.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReadAction {
    /// Bit offset to read from.
    pub from: Offset,
    /// How many bits to read.
    pub size: ReadSize,
    /// How to interpret them.
    pub type_: ReadType,
    /// Byte order.
    pub endianness: Endianness,
    /// Whether the value is signed.
    pub signed: bool,
}

/// How to interpret the bits a [`ReadAction`] produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReadType {
    /// A float.
    Float,
    /// An integer.
    Int,
    /// A string.
    String,
    /// A nested bit array.
    BitArray,
    /// A UTF codepoint.
    UtfCodepoint,
}

/// A bit offset, possibly depending on runtime segment sizes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Offset {
    /// The constant part, in bits.
    pub constant: BigInt,
    /// Multiples of runtime variables contributing to the offset.
    pub variables: Vec<(VariableUsage, u64)>,
    /// Arithmetic that could not be folded into the two fields above.
    pub calculations: Vec<OffsetCalculation>,
}

/// One unfolded arithmetic step in an [`Offset`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OffsetCalculation {
    /// Left operand.
    pub left: Offset,
    /// Right operand.
    pub right: Offset,
    /// The operator.
    pub operator: IntOperator,
}

/// A runtime value a bit-array offset or size depends on.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VariableUsage {
    /// A value read out of an earlier segment of the same pattern.
    PatternSegment(String, ReadAction),
    /// A variable from the surrounding scope.
    OutsideVariable(String),
}

/// How many bits a [`ReadAction`] reads.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReadSize {
    /// A constant number of bits.
    ConstantBits(BigInt),
    /// A runtime variable times a unit.
    VariableBits {
        /// The variable.
        variable: Box<VariableUsage>,
        /// The unit to multiply it by.
        unit: u8,
    },
    /// Arithmetic over two sizes.
    BinaryOperator {
        /// Left operand.
        left: Box<ReadSize>,
        /// Right operand.
        right: Box<ReadSize>,
        /// The operator.
        operator: IntOperator,
    },
    /// Everything left in the bit array.
    RemainingBits,
    /// Everything left, rounded down to whole bytes.
    RemainingBytes,
}
