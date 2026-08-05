//! Differential test over hand-built values, for the variants no fixture
//! reaches.
//!
//! `tests/differential.rs` compares erly's decode of a real `.cache` against
//! `gleam-core`'s decode of the same bytes, by name. That pins every type the
//! corpus actually produces -- but a name is only recorded when the variant
//! carrying it is present, so a variant the corpus never reaches is not
//! pinned by it at all. And the corpus cannot reach most of them: Gleam only
//! writes `inline_functions` for the five functions on its inlining allowlist
//! (`compiler-core/src/inline.rs`, `is_inlinable`), only writes an `Origin`
//! other than `Src` for a `test/` or `dev/` module, and only writes a given
//! `Warning` when a program triggers it.
//!
//! So this suite goes the other way: build an erly value, encode it, decode
//! *that* with `gleam-core`, and compare the shapes. Every variant a
//! constructed value instantiates gets its name pinned against the compiler's
//! spelling, and every struct a constructed value reaches gets its field
//! order pinned, whether or not a Gleam program can produce it today.
//!
//! The coverage target is one instance per enum variant and one instance per
//! struct type. Values beyond that add nothing: the shape walk compares field
//! *names in declaration order*, so a single instance of a struct pins every
//! field of it regardless of what the fields hold. Enums need one instance
//! per variant because an absent variant contributes no name.
//!
//! `gleam_core::inline::InlinableFunction` is `pub(crate)` and therefore
//! unnameable from here, but that does not exclude it: the values are built
//! on erly's side and the compiler-side value is only ever handled as a whole
//! `ModuleInterface`, whose derived `Serialize` walks into the inlining IR
//! without anyone having to name its types.

use bincode::config::{Configuration, Fixint, LittleEndian};
use gleam_core::type_::ModuleInterface as GleamModuleInterface;

use erly_gleam_cache::bigint::{BigInt, Sign};
use erly_gleam_cache::bits::{BitIdx, BitSeq};
use erly_gleam_cache::encode;
use erly_gleam_cache::exhaustiveness::{
    BitArrayMatchedValue, BitArrayTest, Body, BoundValue, CompiledCase, Decision, FallbackCheck,
    IntToBitsError, MatchTest, Offset, OffsetCalculation, ReadAction, ReadSize, ReadType,
    RuntimeCheck, SizeOperator, SizeTest, StringEncoding, Variable, VariableUsage, VariantMatch,
};
use erly_gleam_cache::inline::{
    InlinableArgument, InlinableClause, InlinableExpression, InlinableFunction, InlinableParameter,
    InlinablePattern, InlinableType, InlinableValueConstructor,
};
use erly_gleam_cache::types::{
    AccessorsMap, AssertImpossiblePattern, BitArrayOption, BitArraySegment,
    BitArraySegmentTruncation, CallArg, Character, ComparisonOutcome, Constant, Deprecation,
    EmptyListCheckKind, Endianness, FeatureKind, FieldMap, FloatValue, Implementations,
    ImplicitCallArgOrigin, ImpossibleBitArraySegmentPattern, Inferred, IntOperator,
    InvalidExpression, Layer, LineNumbers, LiteralCollectionKind, ModuleInterface, Names, Opaque,
    Origin, PanicPosition, Publicity, Purity, RecordAccessor, RecordBeingUpdated, RecordUpdateArg,
    Reference, ReferenceKind, References, SrcSpan, TodoKind, TodoOrPanic, Type,
    TypeAliasConstructor, TypeConstructor, TypeValueConstructor, TypeValueConstructorField,
    TypeVar, TypeVariantConstructors, UnreachablePatternReason, ValueConstructor,
    ValueConstructorVariant, VariableDeclaration, VariableOrigin, VariableSyntax, Warning,
};
use erly_gleam_cache::version::{Identifier, Version};

mod common;

use common::shape::assert_same_shape;

fn config() -> Configuration<LittleEndian, Fixint> {
    bincode::config::legacy()
}

/// Encode with erly, decode with `gleam-core`, and compare shapes.
fn round_trips(context: &str, module: &ModuleInterface) {
    let bytes = encode(module).unwrap_or_else(|e| panic!("{context}: erly failed to encode: {e}"));
    let (gleam, consumed): (GleamModuleInterface, usize) =
        bincode::serde::decode_from_slice(&bytes, config())
            .unwrap_or_else(|e| panic!("{context}: gleam-core could not decode erly's bytes: {e}"));
    assert_eq!(
        consumed,
        bytes.len(),
        "{context}: gleam-core left trailing bytes"
    );
    assert_same_shape(context, module, &gleam);
}

// ---------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------

fn span(start: u32, end: u32) -> SrcSpan {
    SrcSpan { start, end }
}

fn version() -> Version {
    Version {
        major: 1,
        minor: 2,
        patch: 3,
        pre: vec![
            Identifier::AlphaNumeric("rc".into()),
            Identifier::Numeric(4),
        ],
        build: Some("build7".into()),
    }
}

/// A [`BigInt`] in `num-bigint`'s canonical form.
///
/// Zero is `(NoSign, [])`, not `(Plus, [0])`. The distinction matters here
/// because `num_bigint::BigInt::from_biguint` *normalises* on the way in --
/// it rewrites a `Plus` sign over a zero magnitude to `NoSign` -- where erly
/// surfaces the sign byte as written. Real Gleam only ever writes the
/// canonical form, so the difference is invisible on a real cache, but a
/// hand-built non-canonical value would show up here as a spurious mismatch
/// on the sign rather than as anything wrong with the mirror.
fn bigint(value: u32) -> BigInt {
    if value == 0 {
        BigInt::new(Sign::NoSign, Vec::new())
    } else {
        BigInt::new(Sign::Plus, vec![value])
    }
}

fn float() -> FloatValue {
    FloatValue::new(2.5).expect("2.5 is not NaN")
}

fn named_type(name: &str) -> Type {
    Type::Named {
        publicity: Publicity::Public,
        package: "gleam_stdlib".into(),
        module: "gleam".into(),
        name: name.into(),
        arguments: Vec::new(),
        inferred_variant: Some(1),
    }
}

/// Every [`Type`] variant, and through them every [`TypeVar`] and
/// [`Publicity`] variant.
fn every_type() -> Type {
    Type::Tuple {
        elements: vec![
            named_type("Int"),
            Type::Named {
                publicity: Publicity::Private,
                package: String::new(),
                module: "my/mod".into(),
                name: "Wibble".into(),
                arguments: vec![named_type("Float")],
                inferred_variant: None,
            },
            Type::Named {
                publicity: Publicity::Internal {
                    attribute_location: Some(span(1, 2)),
                },
                package: String::new(),
                module: "my/mod".into(),
                name: "Hidden".into(),
                arguments: Vec::new(),
                inferred_variant: None,
            },
            Type::Named {
                publicity: Publicity::Internal {
                    attribute_location: None,
                },
                package: String::new(),
                module: "my/mod".into(),
                name: "AlsoHidden".into(),
                arguments: Vec::new(),
                inferred_variant: None,
            },
            Type::Fn {
                arguments: vec![named_type("String")],
                return_: Box::new(named_type("Nil")),
            },
            Type::Var {
                type_: Box::new(TypeVar::Unbound { id: 11 }),
            },
            Type::Var {
                type_: Box::new(TypeVar::Generic { id: 12 }),
            },
            Type::Var {
                type_: Box::new(TypeVar::Link {
                    type_: Box::new(named_type("Bool")),
                }),
            },
        ],
    }
}

fn field_map() -> FieldMap {
    FieldMap {
        arity: 2,
        fields: [("label".to_string(), 0u32)].into_iter().collect(),
    }
}

fn implementations() -> Implementations {
    Implementations {
        gleam: true,
        can_run_on_erlang: true,
        can_run_on_javascript: false,
        uses_erlang_externals: true,
        uses_javascript_externals: false,
    }
}

/// Every [`VariableSyntax`] and [`VariableDeclaration`] variant, paired up.
fn every_variable_origin() -> Vec<VariableOrigin> {
    let syntaxes = [
        VariableSyntax::Variable("name".into()),
        VariableSyntax::LabelShorthand("label".into()),
        VariableSyntax::AssignmentPattern(span(0, 0)),
        VariableSyntax::Generated,
    ];
    let declarations = [
        VariableDeclaration::LetPattern,
        VariableDeclaration::UsePattern,
        VariableDeclaration::ClausePattern,
        VariableDeclaration::FunctionParameter {
            function_name: Some("f".into()),
            index: 1,
        },
        VariableDeclaration::FunctionParameter {
            function_name: None,
            index: 0,
        },
        VariableDeclaration::Generated,
    ];
    syntaxes
        .into_iter()
        .zip(declarations.clone().into_iter().cycle())
        .chain(
            declarations
                .into_iter()
                .map(|declaration| (VariableSyntax::Generated, declaration)),
        )
        .map(|(syntax, declaration)| VariableOrigin {
            syntax,
            declaration,
        })
        .collect()
}

/// Every [`BitArrayOption`] variant.
fn every_bit_array_option() -> Vec<BitArrayOption> {
    let at = span(3, 4);
    vec![
        BitArrayOption::Bytes { location: at },
        BitArrayOption::Int { location: at },
        BitArrayOption::Float { location: at },
        BitArrayOption::Bits { location: at },
        BitArrayOption::Utf8 { location: at },
        BitArrayOption::Utf16 { location: at },
        BitArrayOption::Utf32 { location: at },
        BitArrayOption::Utf8Codepoint { location: at },
        BitArrayOption::Utf16Codepoint { location: at },
        BitArrayOption::Utf32Codepoint { location: at },
        BitArrayOption::Signed { location: at },
        BitArrayOption::Unsigned { location: at },
        BitArrayOption::Big { location: at },
        BitArrayOption::Little { location: at },
        BitArrayOption::Native { location: at },
        BitArrayOption::Size {
            location: at,
            value: Box::new(int_constant()),
            short_form: true,
        },
        BitArrayOption::Unit {
            location: at,
            value: 8,
        },
    ]
}

fn int_constant() -> Constant {
    Constant::Int {
        location: span(0, 1),
        value: "16".into(),
        int_value: bigint(16),
    }
}

/// Every [`Constant`] variant, and through them [`CallArg`],
/// [`ImplicitCallArgOrigin`], [`Inferred`], [`RecordBeingUpdated`],
/// [`RecordUpdateArg`], [`BitArraySegment`], [`BitArrayOption`], and
/// [`InvalidExpression`].
fn every_constant() -> Constant {
    let at = span(5, 6);
    let call_args = |value: Constant| {
        [
            None,
            Some(ImplicitCallArgOrigin::Use),
            Some(ImplicitCallArgOrigin::Pipe),
            Some(ImplicitCallArgOrigin::PatternFieldSpread),
            Some(ImplicitCallArgOrigin::IncorrectArityUse),
            Some(ImplicitCallArgOrigin::RecordUpdate),
        ]
        .into_iter()
        .map(|implicit| CallArg {
            label: Some("radius".into()),
            location: at,
            value: value.clone(),
            implicit,
        })
        .collect::<Vec<_>>()
    };

    Constant::Tuple {
        location: at,
        type_: every_type(),
        elements: vec![
            int_constant(),
            Constant::Float {
                location: at,
                value: "2.5".into(),
                float_value: float(),
            },
            Constant::String {
                location: at,
                value: "hello".into(),
            },
            Constant::List {
                location: at,
                elements: vec![int_constant()],
                type_: named_type("List"),
                tail: Some(Box::new(int_constant())),
            },
            Constant::List {
                location: at,
                elements: Vec::new(),
                type_: named_type("List"),
                tail: None,
            },
            Constant::Record {
                location: at,
                arguments_start_position: 0,
                module: Some(("other".into(), at)),
                name: "Circle".into(),
                arguments: Some(call_args(int_constant())),
                type_: named_type("Shape"),
                field_map: Inferred::Known(field_map()),
                record_constructor: Some(Box::new(value_constructor(record_variant()))),
            },
            Constant::RecordUpdate {
                location: at,
                constructor_location: at,
                module: None,
                name: "Circle".into(),
                record: RecordBeingUpdated {
                    base: Box::new(int_constant()),
                    location: at,
                },
                arguments: vec![RecordUpdateArg {
                    label: "radius".into(),
                    location: at,
                    value: int_constant(),
                }],
                type_: named_type("Shape"),
                field_map: Inferred::Unknown,
            },
            Constant::BitArray {
                location: at,
                segments: vec![BitArraySegment {
                    location: at,
                    value: Box::new(int_constant()),
                    options: every_bit_array_option(),
                    type_: named_type("BitArray"),
                }],
            },
            Constant::Var {
                location: at,
                module: Some(("other".into(), at)),
                name: "shared".into(),
                constructor: Some(Box::new(value_constructor(module_constant_variant(
                    int_constant(),
                )))),
                type_: named_type("Int"),
            },
            Constant::StringConcatenation {
                location: at,
                left: Box::new(Constant::String {
                    location: at,
                    value: "a".into(),
                }),
                right: Box::new(Constant::String {
                    location: at,
                    value: "b".into(),
                }),
            },
            Constant::Invalid {
                location: at,
                type_: named_type("Int"),
                extra_information: Some(InvalidExpression::ModuleSelect {
                    module_name: "other".into(),
                    label: "thing".into(),
                }),
            },
            Constant::Invalid {
                location: at,
                type_: named_type("Int"),
                extra_information: Some(InvalidExpression::UnknownVariable {
                    name: "nope".into(),
                }),
            },
            Constant::Invalid {
                location: at,
                type_: named_type("Int"),
                extra_information: None,
            },
        ],
    }
}

fn record_variant() -> ValueConstructorVariant {
    ValueConstructorVariant::Record {
        name: "Circle".into(),
        arity: 1,
        field_map: Some(field_map()),
        location: span(7, 8),
        module: "my/mod".into(),
        variants_count: 2,
        variant_index: 1,
        documentation: Some(" a circle\n".into()),
    }
}

fn module_constant_variant(literal: Constant) -> ValueConstructorVariant {
    ValueConstructorVariant::ModuleConstant {
        documentation: Some(" a constant\n".into()),
        location: span(9, 10),
        module: "my/mod".into(),
        name: "shared".into(),
        literal,
        implementations: implementations(),
    }
}

fn value_constructor(variant: ValueConstructorVariant) -> ValueConstructor {
    ValueConstructor {
        publicity: Publicity::Public,
        deprecation: Deprecation::Deprecated {
            message: "use the other one".into(),
        },
        variant,
        type_: named_type("Int"),
    }
}

/// Every [`ValueConstructorVariant`], and through them [`Purity`] and
/// [`Deprecation`].
fn every_value() -> Vec<(String, ValueConstructor)> {
    let purities = [
        Purity::Pure,
        Purity::TrustedPure,
        Purity::Impure,
        Purity::Unknown,
    ];
    let mut values = vec![
        (
            "local".to_string(),
            ValueConstructor {
                publicity: Publicity::Private,
                deprecation: Deprecation::NotDeprecated,
                variant: ValueConstructorVariant::LocalVariable {
                    location: span(11, 12),
                    origin: every_variable_origin()
                        .first()
                        .cloned()
                        .expect("at least one variable origin"),
                },
                type_: named_type("Int"),
            },
        ),
        (
            "constant".to_string(),
            value_constructor(module_constant_variant(every_constant())),
        ),
        ("record".to_string(), value_constructor(record_variant())),
    ];
    for (index, purity) in purities.into_iter().enumerate() {
        values.push((
            format!("function_{index}"),
            value_constructor(ValueConstructorVariant::ModuleFn {
                name: format!("function_{index}"),
                field_map: if index == 0 { Some(field_map()) } else { None },
                module: "my/mod".into(),
                arity: 2,
                location: span(13, 14),
                documentation: Some(" a function\n".into()),
                implementations: implementations(),
                external_erlang: Some(("os".into(), "getenv".into())),
                external_javascript: None,
                purity,
            }),
        ));
    }
    values
}

/// Every [`Warning`] variant, and through them [`TodoKind`],
/// [`TodoOrPanic`], [`PanicPosition`], [`EmptyListCheckKind`],
/// [`LiteralCollectionKind`], [`ComparisonOutcome`], [`Layer`],
/// [`FeatureKind`], [`AssertImpossiblePattern`],
/// [`ImpossibleBitArraySegmentPattern`], [`UnreachablePatternReason`], and
/// [`BitArraySegmentTruncation`].
fn every_warning() -> Vec<Warning> {
    let at = span(15, 16);
    let impossible_segment = ImpossibleBitArraySegmentPattern::UnrepresentableInteger {
        value: bigint(300),
        size: 8,
        location: at,
        signed: true,
    };

    let mut warnings = vec![
        Warning::Todo {
            kind: TodoKind::Keyword,
            location: at,
            type_: named_type("Int"),
            names: Names::default(),
        },
        Warning::Todo {
            kind: TodoKind::EmptyFunction {
                function_location: at,
            },
            location: at,
            type_: named_type("Int"),
            names: Names::default(),
        },
        Warning::Todo {
            kind: TodoKind::IncompleteUse,
            location: at,
            type_: named_type("Int"),
            names: Names::default(),
        },
        Warning::Todo {
            kind: TodoKind::EmptyBlock,
            location: at,
            type_: named_type("Int"),
            names: Names::default(),
        },
        Warning::ImplicitlyDiscardedResult { location: at },
        Warning::UnusedLiteral { location: at },
        Warning::UnusedValue { location: at },
        Warning::NoFieldsRecordUpdate { location: at },
        Warning::AllFieldsRecordUpdate {
            location: at,
            record_location: at,
        },
        Warning::UnusedType {
            location: at,
            imported: true,
            name: "Wibble".into(),
        },
        Warning::UnusedConstructor {
            location: at,
            imported: false,
            name: "Wobble".into(),
        },
        Warning::UnusedImportedValue {
            location: at,
            name: "thing".into(),
        },
        Warning::UnusedImportedModule {
            location: at,
            name: "other".into(),
        },
        Warning::UnusedImportedModuleAlias {
            location: at,
            alias: "o".into(),
            module_name: "other".into(),
        },
        Warning::UnusedPrivateModuleConstant {
            location: at,
            name: "k".into(),
        },
        Warning::UnusedPrivateFunction {
            location: at,
            name: "f".into(),
        },
        Warning::UnnecessaryDoubleIntNegation { location: at },
        Warning::UnnecessaryDoubleBoolNegation { location: at },
        Warning::InefficientEmptyListCheck {
            location: at,
            kind: EmptyListCheckKind::Empty,
        },
        Warning::InefficientEmptyListCheck {
            location: at,
            kind: EmptyListCheckKind::NonEmpty,
        },
        Warning::TransitiveDependencyImported {
            location: at,
            module: "other".into(),
            package: "pkg".into(),
        },
        Warning::DeprecatedItem {
            location: at,
            message: "gone".into(),
            layer: Layer::Value,
        },
        Warning::DeprecatedItem {
            location: at,
            message: "gone".into(),
            layer: Layer::Type,
        },
        Warning::UnreachableCasePattern {
            location: at,
            reason: UnreachablePatternReason::DuplicatePattern,
        },
        Warning::UnreachableCasePattern {
            location: at,
            reason: UnreachablePatternReason::ImpossibleVariant,
        },
        Warning::UnreachableCasePattern {
            location: at,
            reason: UnreachablePatternReason::ImpossibleSegments(vec![impossible_segment.clone()]),
        },
        Warning::UnusedDiscardPattern {
            location: at,
            name: "_x".into(),
        },
        Warning::CaseMatchOnLiteralCollection {
            kind: LiteralCollectionKind::List,
            location: at,
        },
        Warning::CaseMatchOnLiteralCollection {
            kind: LiteralCollectionKind::Tuple,
            location: at,
        },
        Warning::CaseMatchOnLiteralCollection {
            kind: LiteralCollectionKind::Record,
            location: at,
        },
        Warning::CaseMatchOnLiteralValue { location: at },
        Warning::OpaqueExternalType { location: at },
        Warning::PipeIntoCallWhichReturnsFunction { location: at },
        Warning::RedundantAssertAssignment { location: at },
        Warning::AssertAssignmentOnImpossiblePattern {
            location: at,
            reason: AssertImpossiblePattern::InferredVariant,
        },
        Warning::AssertAssignmentOnImpossiblePattern {
            location: at,
            reason: AssertImpossiblePattern::ImpossibleSegments {
                segments: vec![impossible_segment],
            },
        },
        Warning::TodoOrPanicUsedAsFunction {
            kind: TodoOrPanic::Todo,
            location: at,
            arguments_location: Some(at),
            arguments: 2,
        },
        Warning::TodoOrPanicUsedAsFunction {
            kind: TodoOrPanic::Panic,
            location: at,
            arguments_location: None,
            arguments: 0,
        },
        Warning::UnreachableCodeAfterPanic {
            location: at,
            panic_position: PanicPosition::PreviousFunctionArgument,
        },
        Warning::UnreachableCodeAfterPanic {
            location: at,
            panic_position: PanicPosition::LastFunctionArgument,
        },
        Warning::UnreachableCodeAfterPanic {
            location: at,
            panic_position: PanicPosition::EchoExpression,
        },
        Warning::UnreachableCodeAfterPanic {
            location: at,
            panic_position: PanicPosition::PreviousExpression,
        },
        Warning::RedundantPipeFunctionCapture { location: at },
        Warning::JavaScriptIntUnsafe { location: at },
        Warning::AssertLiteralBool { location: at },
        Warning::BitArraySegmentTruncatedValue {
            truncation: BitArraySegmentTruncation {
                truncated_value: bigint(300),
                truncated_into: bigint(44),
                value_location: at,
                segment_bits: 8,
            },
            location: at,
        },
        Warning::ModuleImportedTwice {
            name: "other".into(),
            first: at,
            second: span(17, 18),
        },
        Warning::TopLevelDefinitionShadowsImport {
            location: at,
            name: "thing".into(),
        },
        Warning::RedundantComparison {
            location: at,
            outcome: ComparisonOutcome::AlwaysFails,
        },
        Warning::RedundantComparison {
            location: at,
            outcome: ComparisonOutcome::AlwaysSucceeds,
        },
        Warning::UnusedRecursiveArgument { location: at },
        Warning::JavaScriptBitArrayUnsafeInt {
            location: at,
            size: bigint(64),
        },
    ];

    for feature_kind in every_feature_kind() {
        warnings.push(Warning::FeatureRequiresHigherGleamVersion {
            location: at,
            minimum_required_version: version(),
            wrongfully_allowed_version: Version::new(1, 0, 0),
            feature_kind,
        });
    }

    for origin in every_variable_origin() {
        warnings.push(Warning::UnusedVariable {
            location: at,
            origin,
        });
    }

    warnings
}

/// Every [`FeatureKind`] variant.
fn every_feature_kind() -> Vec<FeatureKind> {
    vec![
        FeatureKind::LabelShorthandSyntax,
        FeatureKind::ConstantStringConcatenation,
        FeatureKind::ArithmeticInGuards,
        FeatureKind::ConcatenateInGuards,
        FeatureKind::UnannotatedUtf8StringSegment,
        FeatureKind::UnannotatedFloatSegment,
        FeatureKind::NestedTupleAccess,
        FeatureKind::InternalAnnotation,
        FeatureKind::AtInJavascriptModules,
        FeatureKind::RecordUpdateVariantInference,
        FeatureKind::RecordAccessVariantInference,
        FeatureKind::LetAssertWithMessage,
        FeatureKind::VariantWithDeprecatedAnnotation,
        FeatureKind::JavaScriptUnalignedBitArray,
        FeatureKind::BoolAssert,
        FeatureKind::ExternalCustomType,
        FeatureKind::ConstantRecordUpdate,
        FeatureKind::ExpressionInSegmentSize,
    ]
}

// ---------------------------------------------------------------------------
// The inlining IR and the compiled decision tree
// ---------------------------------------------------------------------------

fn tree_variable(id: u64) -> Variable {
    Variable {
        id,
        type_: named_type("Int"),
    }
}

/// Every [`VariableUsage`] variant. Keys of the `im::HashMap` on Gleam's side,
/// so they have to stay distinct.
fn every_variable_usage() -> Vec<VariableUsage> {
    vec![
        VariableUsage::PatternSegment("segment".into(), read_action(ReadType::Int)),
        VariableUsage::OutsideVariable("outside".into()),
    ]
}

/// An [`Offset`], reaching [`OffsetCalculation`], [`VariableUsage`], and
/// [`IntOperator`].
fn offset(with_calculations: bool) -> Offset {
    Offset {
        constant: bigint(8),
        variables: every_variable_usage()
            .into_iter()
            .enumerate()
            .map(|(index, usage)| (usage, index as u64 + 1))
            .collect(),
        calculations: if with_calculations {
            [
                IntOperator::Add,
                IntOperator::Subtract,
                IntOperator::Multiply,
                IntOperator::Divide,
                IntOperator::Remainder,
            ]
            .into_iter()
            .map(|operator| OffsetCalculation {
                left: offset(false),
                right: offset(false),
                operator,
            })
            .collect()
        } else {
            Vec::new()
        },
    }
}

fn read_action(type_: ReadType) -> ReadAction {
    ReadAction {
        from: Offset {
            constant: bigint(0),
            variables: Vec::new(),
            calculations: Vec::new(),
        },
        size: ReadSize::ConstantBits(bigint(8)),
        type_,
        endianness: Endianness::Big,
        signed: false,
    }
}

/// Every [`ReadSize`] variant, and through them [`IntOperator`].
fn every_read_size() -> Vec<ReadSize> {
    vec![
        ReadSize::ConstantBits(bigint(16)),
        ReadSize::VariableBits {
            variable: Box::new(VariableUsage::OutsideVariable("n".into())),
            unit: 8,
        },
        ReadSize::BinaryOperator {
            left: Box::new(ReadSize::RemainingBits),
            right: Box::new(ReadSize::RemainingBytes),
            operator: IntOperator::Multiply,
        },
        ReadSize::RemainingBits,
        ReadSize::RemainingBytes,
    ]
}

/// Every [`ReadType`] and [`Endianness`] variant, spread over the read sizes.
fn every_read_action() -> Vec<ReadAction> {
    let types = [
        ReadType::Float,
        ReadType::Int,
        ReadType::String,
        ReadType::BitArray,
        ReadType::UtfCodepoint,
    ];
    let endiannesses = [Endianness::Big, Endianness::Little];
    types
        .into_iter()
        .zip(every_read_size().into_iter().cycle())
        .zip(endiannesses.into_iter().cycle())
        .map(|((type_, size), endianness)| ReadAction {
            from: offset(true),
            size,
            type_,
            endianness,
            signed: true,
        })
        .chain(every_read_size().into_iter().map(|size| ReadAction {
            from: offset(false),
            size,
            type_: ReadType::Int,
            endianness: Endianness::Little,
            signed: false,
        }))
        .collect()
}

/// A [`BitSeq`], which is the one corner of the format whose bytes depend on
/// a Rust type path (`bitvec` writes `core::any::type_name::<Msb0>()`).
/// Gleam's decoder is `bitvec`'s own, which validates the order string, the
/// register width, the head index, and that the live bits fit the backing
/// store -- so this round trip is what proves erly's mirror satisfies those
/// invariants rather than merely resembling them.
/// The bits outside `[head, head + bits)` have to be zero. `bitvec`'s
/// `Domain` serialiser masks the dead bits of a partial edge element on the
/// way out, so a `BitSeq` carrying nonzero dead bits would come back from the
/// compiler with them cleared -- a difference in the test's data, not in the
/// mirror. With `head = 3` and `bits = 9` the live range is bit 3 of the first
/// element through bit 3 of the second, so the first element's top three bits
/// and the second's bottom four have to be clear.
fn bit_seq() -> BitSeq {
    BitSeq::new(
        erly_gleam_cache::bits::MSB0_ORDER.to_string(),
        BitIdx::new(8, 3).expect("head index 3 fits a u8 store"),
        9,
        vec![0b0001_1011, 0b1100_0000],
    )
    .expect("3 + 9 bits fit two bytes")
}

/// Every [`BitArrayMatchedValue`] variant, and through them
/// [`IntToBitsError`], [`StringEncoding`], and [`BitSeq`].
fn every_matched_value() -> Vec<BitArrayMatchedValue> {
    let at = span(19, 20);
    let mut values = vec![
        BitArrayMatchedValue::LiteralFloat("1.5".into()),
        BitArrayMatchedValue::Variable("x".into()),
        BitArrayMatchedValue::Discard("_x".into()),
        BitArrayMatchedValue::Assign {
            name: "y".into(),
            value: Box::new(BitArrayMatchedValue::Variable("x".into())),
        },
    ];
    for bits in [
        Ok(bit_seq()),
        Err(IntToBitsError::Unrepresentable { size: 8 }),
        Err(IntToBitsError::ExceedsMaximumSize),
        Err(IntToBitsError::NonConstantSize),
    ] {
        values.push(BitArrayMatchedValue::LiteralInt {
            value: bigint(300),
            location: at,
            bits,
        });
    }
    for encoding in [
        StringEncoding::Utf8,
        StringEncoding::Utf16,
        StringEncoding::Utf32,
    ] {
        values.push(BitArrayMatchedValue::LiteralString {
            value: "hi".into(),
            encoding,
            bytes: vec![0x68, 0x69],
        });
    }
    values
}

/// Every [`BitArrayTest`] variant, and through them [`SizeTest`],
/// [`SizeOperator`], [`MatchTest`], and [`BitArrayMatchedValue`].
fn every_bit_array_test() -> Vec<BitArrayTest> {
    let mut tests = vec![
        BitArrayTest::Size(SizeTest {
            operator: SizeOperator::GreaterEqual,
            size: offset(true),
        }),
        BitArrayTest::Size(SizeTest {
            operator: SizeOperator::Equal,
            size: offset(false),
        }),
        BitArrayTest::CatchAllIsBytes {
            size_so_far: offset(false),
        },
    ];
    for size in every_read_size() {
        tests.push(BitArrayTest::ReadSizeIsNotNegative { size });
    }
    for read_action in every_read_action() {
        tests.push(BitArrayTest::SegmentIsFiniteFloat { read_action });
    }
    for (value, read_action) in every_matched_value()
        .into_iter()
        .zip(every_read_action().into_iter().cycle())
    {
        tests.push(BitArrayTest::Match(MatchTest { value, read_action }));
    }
    tests
}

/// Every [`RuntimeCheck`] variant, and through them [`VariantMatch`] and the
/// bit-array test machinery.
fn every_runtime_check() -> Vec<RuntimeCheck> {
    let mut checks = vec![
        RuntimeCheck::Int {
            int_value: bigint(7),
        },
        RuntimeCheck::Float {
            float_value: float(),
        },
        RuntimeCheck::String { value: "s".into() },
        RuntimeCheck::StringPrefix {
            prefix: "pre".into(),
            rest: tree_variable(1),
        },
        RuntimeCheck::Tuple {
            size: 2,
            elements: vec![tree_variable(2), tree_variable(3)],
        },
        RuntimeCheck::Variant {
            match_: VariantMatch::ExplicitlyMatchedOn {
                used_name: "Ok".into(),
                name: "Ok".into(),
                module: Some("gleam".into()),
            },
            index: 0,
            labels: vec![(0, "value".to_string())],
            fields: vec![tree_variable(4)],
        },
        RuntimeCheck::Variant {
            match_: VariantMatch::ExplicitlyMatchedOn {
                used_name: "Error".into(),
                name: "Error".into(),
                module: None,
            },
            index: 1,
            labels: Vec::new(),
            fields: Vec::new(),
        },
        RuntimeCheck::Variant {
            match_: VariantMatch::NeverExplicitlyMatchedOn {
                name: "Hidden".into(),
            },
            index: 2,
            labels: Vec::new(),
            fields: Vec::new(),
        },
        RuntimeCheck::NonEmptyList {
            first: tree_variable(5),
            rest: tree_variable(6),
        },
        RuntimeCheck::EmptyList,
    ];
    for test in every_bit_array_test() {
        checks.push(RuntimeCheck::BitArray { test });
    }
    checks
}

/// Every [`BoundValue`] variant, and through it [`ReadAction`].
fn every_bound_value() -> Vec<(String, BoundValue)> {
    vec![
        ("a".to_string(), BoundValue::Variable(tree_variable(7))),
        ("b".to_string(), BoundValue::LiteralString("literal".into())),
        ("c".to_string(), BoundValue::LiteralInt(bigint(9))),
        ("d".to_string(), BoundValue::LiteralFloat("1.25".into())),
        (
            "e".to_string(),
            BoundValue::BitArraySlice {
                bit_array: tree_variable(8),
                read_action: read_action(ReadType::BitArray),
            },
        ),
    ]
}

fn body(clause_index: u64) -> Body {
    Body {
        bindings: every_bound_value(),
        clause_index,
    }
}

/// Every [`Decision`] and [`FallbackCheck`] variant, and through them
/// [`RuntimeCheck`], [`Body`], [`BoundValue`], and [`Variable`].
fn every_decision() -> Decision {
    let checks = every_runtime_check();

    let innermost = Decision::Switch {
        var: tree_variable(9),
        choices: vec![(RuntimeCheck::EmptyList, Decision::Fail)],
        fallback: Box::new(Decision::Guard {
            guard: 0,
            if_true: body(1),
            if_false: Box::new(Decision::Run { body: body(2) }),
        }),
        fallback_check: Box::new(FallbackCheck::InfiniteCatchAll),
    };

    let middle = Decision::Switch {
        var: tree_variable(10),
        choices: vec![(RuntimeCheck::EmptyList, innermost)],
        fallback: Box::new(Decision::Run { body: body(3) }),
        fallback_check: Box::new(FallbackCheck::RuntimeCheck {
            check: Box::new(RuntimeCheck::EmptyList),
        }),
    };

    Decision::Switch {
        var: tree_variable(11),
        choices: checks
            .iter()
            .cloned()
            .map(|check| (check, Decision::Run { body: body(4) }))
            .collect(),
        fallback: Box::new(middle),
        fallback_check: Box::new(FallbackCheck::CatchAll {
            ignored_checks: checks,
        }),
    }
}

/// Every [`InlinableType`] variant.
fn every_inlinable_type() -> InlinableType {
    InlinableType::Function {
        arguments: vec![
            InlinableType::BitArray,
            InlinableType::Bool,
            InlinableType::Float,
            InlinableType::Int,
            InlinableType::List(Box::new(InlinableType::Nil)),
            InlinableType::Nil,
            InlinableType::Result {
                ok: Box::new(InlinableType::Int),
                error: Box::new(InlinableType::String),
            },
            InlinableType::String,
            InlinableType::UtfCodepoint,
            InlinableType::Other,
        ],
        return_: Box::new(InlinableType::Nil),
    }
}

/// Every type in the inlining IR: [`InlinableFunction`],
/// [`InlinableParameter`], [`InlinableExpression`], [`InlinableClause`],
/// [`InlinablePattern`], [`InlinableValueConstructor`],
/// [`InlinableArgument`], [`InlinableType`], and the whole compiled decision
/// tree hanging off [`CompiledCase`].
fn every_inlinable_function() -> InlinableFunction {
    let variable = |name: &str, constructor| InlinableExpression::Variable {
        name: name.to_string(),
        constructor,
        type_: every_inlinable_type(),
    };

    InlinableFunction {
        parameters: vec![
            InlinableParameter {
                label: Some("first".into()),
                name: "a".into(),
            },
            InlinableParameter {
                label: None,
                name: "b".into(),
            },
        ],
        body: vec![
            variable("a", InlinableValueConstructor::LocalVariable),
            variable(
                "map",
                InlinableValueConstructor::Function {
                    name: "map".into(),
                    module: "gleam/result".into(),
                },
            ),
            variable(
                "Ok",
                InlinableValueConstructor::Record {
                    name: "Ok".into(),
                    module: "gleam".into(),
                },
            ),
            InlinableExpression::Call {
                function: Box::new(variable("f", InlinableValueConstructor::LocalVariable)),
                arguments: vec![
                    InlinableArgument {
                        label: Some("x".into()),
                        value: variable("a", InlinableValueConstructor::LocalVariable),
                    },
                    InlinableArgument {
                        label: None,
                        value: variable("b", InlinableValueConstructor::LocalVariable),
                    },
                ],
                type_: InlinableType::Nil,
            },
            InlinableExpression::Case {
                subjects: vec![variable("a", InlinableValueConstructor::LocalVariable)],
                clauses: vec![InlinableClause {
                    pattern: vec![
                        InlinablePattern::Constructor {
                            name: "Ok".into(),
                            module: "gleam".into(),
                            arguments: vec![
                                InlinableArgument {
                                    label: Some("value".into()),
                                    value: InlinablePattern::Variable { name: "v".into() },
                                },
                                InlinableArgument {
                                    label: None,
                                    value: InlinablePattern::Variable { name: "w".into() },
                                },
                            ],
                        },
                        InlinablePattern::Variable {
                            name: "other".into(),
                        },
                    ],
                    body: variable("v", InlinableValueConstructor::LocalVariable),
                }],
                compiled_case: Box::new(CompiledCase {
                    tree: every_decision(),
                    subject_variables: vec![tree_variable(12), tree_variable(13)],
                }),
                type_: InlinableType::Nil,
            },
        ],
        inlinable_parameters: vec!["a".into()],
    }
}

// ---------------------------------------------------------------------------
// Assembly
// ---------------------------------------------------------------------------

fn skeleton(origin: Origin) -> ModuleInterface {
    ModuleInterface {
        name: "my/mod".into(),
        origin,
        package: "my_package".into(),
        types: std::collections::BTreeMap::new(),
        types_value_constructors: std::collections::BTreeMap::new(),
        values: std::collections::BTreeMap::new(),
        accessors: std::collections::BTreeMap::new(),
        line_numbers: LineNumbers {
            line_starts: vec![0, 10, 20],
            length: 30,
            mapping: [(
                5,
                Character {
                    length_utf8: 3,
                    length_utf16: 1,
                },
            )]
            .into_iter()
            .collect(),
        },
        src_path: "src/my/mod.gleam".into(),
        is_internal: true,
        warnings: Vec::new(),
        minimum_required_version: version(),
        type_aliases: std::collections::BTreeMap::new(),
        documentation: vec![" module docs\n".into()],
        contains_echo: true,
        references: References::default(),
        inline_functions: std::collections::BTreeMap::new(),
    }
}

/// Everything, in one module.
fn everything() -> ModuleInterface {
    let mut module = skeleton(Origin::Src);

    module.types.insert(
        "Wibble".to_string(),
        TypeConstructor {
            publicity: Publicity::Public,
            origin: span(21, 22),
            module: "my/mod".into(),
            parameters: vec![named_type("a")],
            type_: every_type(),
            deprecation: Deprecation::Deprecated {
                message: "gone".into(),
            },
            documentation: Some(" a type\n".into()),
        },
    );

    for (name, opaque) in [("Wibble", Opaque::NotOpaque), ("Hidden", Opaque::Opaque)] {
        module.types_value_constructors.insert(
            name.to_string(),
            TypeVariantConstructors {
                type_parameters_ids: vec![1, 2],
                opaque,
                variants: vec![TypeValueConstructor {
                    name: "Wibble".into(),
                    parameters: vec![
                        TypeValueConstructorField {
                            type_: named_type("Int"),
                            label: Some("first".into()),
                            documentation: Some(" a field\n".into()),
                        },
                        TypeValueConstructorField {
                            type_: named_type("Int"),
                            label: None,
                            documentation: None,
                        },
                    ],
                    documentation: Some(" a constructor\n".into()),
                }],
            },
        );
    }

    module.values.extend(every_value());

    module.accessors.insert(
        "Wibble".to_string(),
        AccessorsMap {
            publicity: Publicity::Public,
            type_: named_type("Wibble"),
            shared_accessors: [(
                "first".to_string(),
                RecordAccessor {
                    index: 0,
                    label: "first".into(),
                    type_: named_type("Int"),
                    documentation: Some(" a field\n".into()),
                },
            )]
            .into_iter()
            .collect(),
            variant_specific_accessors: vec![
                [(
                    "second".to_string(),
                    RecordAccessor {
                        index: 1,
                        label: "second".into(),
                        type_: named_type("Int"),
                        documentation: None,
                    },
                )]
                .into_iter()
                .collect(),
            ],
            variant_positional_accessors: vec![vec![named_type("Int")]],
        },
    );

    module.type_aliases.insert(
        "Alias".to_string(),
        TypeAliasConstructor {
            publicity: Publicity::Private,
            module: "my/mod".into(),
            type_: named_type("Int"),
            arity: 1,
            deprecation: Deprecation::NotDeprecated,
            documentation: None,
            origin: span(23, 24),
            parameters: vec![named_type("a")],
        },
    );

    module.warnings = every_warning();

    let kinds = [
        ReferenceKind::Qualified {
            module_alias: "other".into(),
            module_location: span(25, 30),
        },
        ReferenceKind::Unqualified,
        ReferenceKind::Import(span(25, 26)),
        ReferenceKind::Definition,
        ReferenceKind::Alias,
    ];
    let references: Vec<Reference> = kinds
        .into_iter()
        .map(|kind| Reference {
            location: span(25, 26),
            kind,
        })
        .collect();
    module.references = References {
        imported_modules: ["other".to_string(), "another".to_string()]
            .into_iter()
            .collect(),
        value_references: [(
            ("other".to_string(), "thing".to_string()),
            references.clone(),
        )]
        .into_iter()
        .collect(),
        type_references: [(("other".to_string(), "Thing".to_string()), references)]
            .into_iter()
            .collect(),
        module_references: Default::default(),
        label_references: Default::default(),
        label_definitions: Default::default(),
    };

    module
        .inline_functions
        .insert("inlined".to_string(), every_inlinable_function());

    module
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// The whole constructed corpus: one instance of every enum variant and every
/// struct type erly mirrors, through the compiler's decoder and back out as a
/// named shape.
#[test]
fn every_constructed_variant_agrees_with_gleam() {
    round_trips("everything", &everything());
}

/// `Origin` is a scalar field, so its three variants need three modules.
/// `Test` and `Dev` are unreachable from the corpus, which is built from
/// `src/` modules.
#[test]
fn every_origin_agrees_with_gleam() {
    for origin in [Origin::Src, Origin::Test, Origin::Dev] {
        round_trips(&format!("origin {origin:?}"), &skeleton(origin));
    }
}

/// The comparison is only worth anything if a wrong value fails it. Feed
/// `gleam-core` bytes erly wrote for a *different* module and assert the walk
/// notices, so a silently-broken oracle cannot report success forever.
#[test]
fn the_constructed_comparison_can_fail() {
    use common::shape::{diff, shape_of};

    let one = shape_of(&skeleton(Origin::Src));
    let other = shape_of(&skeleton(Origin::Dev));
    let mismatch = diff(&one, &other).expect("Src and Dev must not compare equal");
    assert!(
        mismatch.path.contains("origin"),
        "expected the mismatch to name `origin`, got {mismatch}"
    );
}
