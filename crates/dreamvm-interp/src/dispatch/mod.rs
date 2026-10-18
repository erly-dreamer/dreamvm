//! Per-group opcode handlers extracted from the monolithic `dispatch_loop`.
//!
//! The dispatch loop in `lib.rs` is a single giant `match instruction { ... }`
//! with one arm per BEAM opcode. Cohesive, self-contained opcode groups are
//! pulled out into submodules here so the main match stays readable as the
//! opcode set grows.
//!
//! ## Contract
//!
//! Two shapes live here. The `guards`, `data`, `float`, `records`, `maps` and
//! `bit_syntax` modules are `impl Dispatcher` blocks: opcode-method families
//! that moved out of `lib.rs` unchanged and still read the dispatcher's loop
//! state. The other modules follow the contract below.
//!
//! Each handler is a free function taking `&mut ProcessImpl<P>` plus whatever
//! operands the opcode carries. A handler is responsible for advancing
//! `process.ip` exactly as the original arm did: the main loop simply calls the
//! handler with `?` and falls through to the next iteration. Handlers in this
//! module never touch `cur_module` (the loop-local active-module binding) other
//! than reading it for label resolution, and never raise through the
//! `raise_exc!` catch/try machinery -- opcodes that need either of those stay
//! in the main match. This keeps the extracted surface free of the loop's
//! control-flow plumbing.

pub(crate) mod binary;

pub(crate) mod bit_syntax;
pub(crate) mod data;
pub(crate) mod float;
pub(crate) mod guards;
pub(crate) mod maps;
pub(crate) mod records;
pub(crate) mod runtime_code_loading;
pub(crate) mod runtime_erts_internal;
pub(crate) mod runtime_native_info;
pub(crate) mod runtime_system_info;
