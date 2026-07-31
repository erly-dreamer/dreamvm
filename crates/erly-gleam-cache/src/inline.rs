//! Cross-module inlinable functions.
//!
//! A function Gleam is willing to inline into a caller in another module has
//! its body stored in the cache in a reduced IR (`compiler-core/src/inline.rs`).
//! Source locations are deliberately omitted from that IR to keep caches
//! small, so nothing here carries a span.

use serde::{Deserialize, Serialize};

use crate::exhaustiveness::CompiledCase;

/// A function the compiler may inline into a caller in another module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlinableFunction {
    /// The function's parameters.
    pub parameters: Vec<InlinableParameter>,
    /// The function's body, as a sequence of expressions.
    pub body: Vec<InlinableExpression>,
    /// Parameters referenced exactly once, which can themselves be inlined
    /// into the body at the call site.
    pub inlinable_parameters: Vec<String>,
}

/// A parameter of an [`InlinableFunction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlinableParameter {
    /// The parameter's label, when it has one.
    pub label: Option<String>,
    /// The parameter's name.
    pub name: String,
}

/// An expression in the inlining IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlinableExpression {
    /// A `case` expression.
    Case {
        /// The subjects being matched.
        subjects: Vec<InlinableExpression>,
        /// The clauses.
        clauses: Vec<InlinableClause>,
        /// The precompiled decision tree.
        compiled_case: Box<CompiledCase>,
        /// The expression's type.
        type_: InlinableType,
    },
    /// A variable reference.
    Variable {
        /// The name referenced.
        name: String,
        /// What the name resolves to.
        constructor: InlinableValueConstructor,
        /// The expression's type.
        type_: InlinableType,
    },
    /// A function call.
    Call {
        /// The function being called.
        function: Box<InlinableExpression>,
        /// The arguments.
        arguments: Vec<InlinableArgument<InlinableExpression>>,
        /// The expression's type.
        type_: InlinableType,
    },
}

/// A `case` clause in the inlining IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlinableClause {
    /// One pattern per subject.
    pub pattern: Vec<InlinablePattern>,
    /// The clause body.
    pub body: InlinableExpression,
}

/// A pattern in the inlining IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlinablePattern {
    /// A constructor pattern.
    Constructor {
        /// Constructor name.
        name: String,
        /// Declaring module.
        module: String,
        /// Field patterns.
        arguments: Vec<InlinableArgument<InlinablePattern>>,
    },
    /// A binding.
    Variable {
        /// The bound name.
        name: String,
    },
}

/// What a variable reference in the inlining IR resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlinableValueConstructor {
    /// A parameter or local binding.
    LocalVariable,
    /// A module function.
    Function {
        /// Function name.
        name: String,
        /// Declaring module.
        module: String,
    },
    /// A custom-type constructor.
    Record {
        /// Constructor name.
        name: String,
        /// Declaring module.
        module: String,
    },
}

/// A labelled argument in the inlining IR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlinableArgument<T> {
    /// The argument's label, when it has one.
    pub label: Option<String>,
    /// The argument's value or pattern.
    pub value: T,
}

/// A type in the inlining IR.
///
/// A coarser view than [`crate::types::Type`]: the inliner only needs to
/// distinguish the prelude types plus "something else".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InlinableType {
    /// `BitArray`.
    BitArray,
    /// `Bool`.
    Bool,
    /// `Float`.
    Float,
    /// `Int`.
    Int,
    /// `List(a)`.
    List(Box<InlinableType>),
    /// `Nil`.
    Nil,
    /// `Result(a, e)`.
    Result {
        /// The success type.
        ok: Box<InlinableType>,
        /// The error type.
        error: Box<InlinableType>,
    },
    /// `String`.
    String,
    /// `UtfCodepoint`.
    UtfCodepoint,
    /// A function type.
    Function {
        /// Parameter types.
        arguments: Vec<InlinableType>,
        /// Return type.
        return_: Box<InlinableType>,
    },
    /// Anything else.
    Other,
}
