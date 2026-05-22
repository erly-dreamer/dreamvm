//! BEAM generic-instruction (`Code` chunk) disassembler.
//!
//! Decodes the one structural chunk `rizer-beam-format` leaves opaque
//! into typed, resolved instructions: `move {atom, undef} {x,0}`
//! rather than a wall of tagged bytes. See
//! `docs/crates/rizer-beam-disasm.md` for scope, the trust model, the
//! performance budget, and the deferred `Type`-chunk / OTP-29 tail.
//!
//! Reference: OTP `lib/compiler/src/beam_disasm.erl` (the decode) and
//! `lib/compiler/src/genop.tab` (the opcode table). We follow them; we
//! do not guess bit layouts.
//!
//! This crate is layer 3 per ADR 0001 (over `rizer-beam-format`,
//! layer 2). Sans-io per ADR 0002 (pure function over already-parsed
//! bytes; no async, no salsa). Identity types come from
//! [`rizer_symbols`] per ADR 0004.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decode;
mod error;
mod opcodes;
mod operand;
mod resolve;

pub use decode::{Disassembly, Function, Instruction, SourceLocation, disassemble};
pub use error::DisasmError;
pub use opcodes::Opcode;
pub use operand::{Alloc, AllocKind, Lambda, Operand};
