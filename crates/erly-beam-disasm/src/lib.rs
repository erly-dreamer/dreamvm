//! Decode the `Code` chunk of a BEAM module into typed, resolved
//! instructions.
//!
//! [`erly_beam_format`] parses a `.beam` file into its IFF chunks but
//! leaves the `Code` chunk as raw bytes. This crate decodes those bytes
//! into a [`Disassembly`]: the complete lambda table plus one entry per
//! function, each a list of [`Instruction`]s whose [`Operand`]s are
//! resolved against the module's atom, import, literal, string, lambda,
//! and line tables. The output reads like `move {atom, undef} {x,0}`
//! rather than a wall of tagged bytes.
//!
//! ## Quick start
//!
//! ```
//! use erly_beam_disasm::disassemble;
//! use erly_beam_format::ParsedBeam;
//!
//! // A minimal .beam: module `m` with one zero-arity function `f/0`
//! // whose body is just `return`.
//! let beam: &[u8] = &[
//!     // IFF container: "FOR1", form size, "BEAM".
//!     b'F', b'O', b'R', b'1', 0, 0, 0, 0x58, b'B', b'E', b'A', b'M',
//!     // AtU8: 2 atoms, "m" (the module name) and "f".
//!     b'A', b't', b'U', b'8', 0, 0, 0, 8, 0, 0, 0, 2, 1, b'm', 1, b'f',
//!     // Code: 20-byte sub-header, then the instruction stream
//!     // `func_info m f 0`, `label 1`, `return`, `int_code_end`.
//!     b'C', b'o', b'd', b'e', 0, 0, 0, 0x1c,
//!     0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x13, 0, 0, 0, 1, 0, 0, 0, 1,
//!     2, 0x12, 0x22, 0, 1, 0x10, 0x13, 3,
//!     // ExpT, ImpT (empty), StrT (empty): the remaining mandatory chunks.
//!     b'E', b'x', b'p', b'T', 0, 0, 0, 4, 0, 0, 0, 0,
//!     b'I', b'm', b'p', b'T', 0, 0, 0, 4, 0, 0, 0, 0,
//!     b'S', b't', b'r', b'T', 0, 0, 0, 0,
//! ];
//!
//! let parsed = ParsedBeam::parse(beam).unwrap();
//! let disasm = disassemble(&parsed).unwrap();
//!
//! assert_eq!(disasm.module.as_str(), "m");
//! let f = &disasm.functions[0];
//! assert_eq!((f.name.as_str(), f.arity), ("f", 0));
//! // func_info, entry label, return (int_code_end terminates the segment).
//! assert_eq!(f.instructions.len(), 3);
//! assert_eq!(f.instructions[2].op.name, "return");
//! ```
//!
//! ## Background
//!
//! A compiled `.beam` module is a sequence of IFF chunks. The `Code`
//! chunk holds the instruction stream: a flat run of opcodes (from
//! OTP's `genop.tab`, opcodes 1-191) each followed by a fixed number
//! of compact-term operands. Operands encode registers (`{x,N}`,
//! `{y,N}`), labels, atoms, literals, and inline integers using a
//! self-describing tag-byte scheme.
//!
//! Raw operand bytes are not directly useful on their own: an atom
//! operand is a table index, an external call names an import-table
//! slot, a string operand is a slice into the string table. This crate
//! resolves every table reference in one pass, so a caller sees
//! [`Operand::Atom`], [`Operand::ExtFunc`], [`Operand::String`], and
//! the other resolved variants rather than bare indices.
//!
//! ## Main entry points
//!
//! Executable loaders use [`ParsedBeam::parse_executable`] and lend decoded
//! sibling tables to [`disassemble_executable`]. It honors executable header,
//! table and source-location semantics while the tooling API remains unchanged.
//!

//! - [`disassemble`] - decode a parsed module's `Code` chunk into a
//!   [`Disassembly`].
//! - [`Disassembly`] - the top-level result: the module atom, sub-header
//!   fields, complete `FunT` table, and one [`Function`] per function in
//!   code order.
//! - [`Instruction`] / [`Operand`] / [`Opcode`] - the decoded
//!   instruction shape. Operands stay in wire order; semantic roles
//!   (fail label, destination, ...) follow from the opcode.
//! - [`DisasmError`] - typed errors for every malformed-byte case
//!   (truncated header, unknown opcode, out-of-range table index, ...).
//!
//! ## Related crates
//!
//! - [`erly_beam_format`] - parses the `.beam` IFF container and
//!   supplies the [`erly_beam_format::ParsedBeam`] this crate decodes,
//!   plus the atom / import / literal / line tables the resolve pass
//!   consults.
//! - [`erly_symbols`] - the [`erly_symbols::Atom`] identity type
//!   carried by resolved atom and function operands.
//! - [`erly_etf`] - the [`erly_etf::Term`] type used for resolved
//!   literal-table operands, and [`erly_etf::BigInt`] for inline
//!   integers that exceed `i64`.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: a pure function over already-parsed bytes. No sockets, no
//! runtime, no threads. Decode only; this crate does not re-encode or
//! reassemble instructions.
//!
//! Operands are preserved in wire order. OTP's `beam_disasm.erl`
//! regroups operands per instruction into Erlang-tuple shapes; this
//! crate keeps the original ordering so a caller can map each
//! instruction back to its bytes one-to-one. Source locations for
//! `line` instructions are attached out-of-band via
//! [`Instruction::location`] rather than rewriting the operand list.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod structure;
pub use structure::validate_executable_structure;

mod decode;
mod error;
mod opcodes;
mod operand;
mod resolve;
mod types;

pub use decode::{
    Disassembly, ExecutableTables, Function, Instruction, SourceLocation, disassemble,
    disassemble_executable,
};
pub use error::DisasmError;
// `DisasmError::MalformedCompileInfo` carries a `TermDescription` in a
// public field, so consumers pattern-matching the variant can name the
// type without taking a direct `erly-etf` dependency. The same applies
// to the rest of the foreign vocabulary this crate hands back:
// `disassemble` takes a `ParsedBeam`, `DisasmError::ChunkDecode` sources
// a `BeamError`, `Operand::{BigInteger, UOverflow}` carry `BigInt`,
// `Operand::Literal` carries `Term`, and `Disassembly::module` is an
// `Atom`. `LiteralIndex` is defined by this crate because it names a
// compact-term reference into the BEAM module's `LitT` table.
pub use erly_beam_format::{BeamError, Import, LineTable, ParsedBeam};
pub use erly_etf::{BigInt, Term, TermDescription};
pub use erly_symbols::Atom;
pub use opcodes::Opcode;
pub use operand::{Alloc, AllocKind, Lambda, LiteralIndex, Operand};
pub use types::{BeamType, BeamTypeBound, BeamTypeKind, BeamTypeRange};
