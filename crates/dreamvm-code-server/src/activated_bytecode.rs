//! Compact runtime fetch and immutable function-head coordinates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

use dreamvm_ir::{DreamModule, Instruction, Operand, Register};
use dreamvm_native_code::NativeExecutionProduct;

use crate::activated_module::ActivatedExecutionModuleBuildRejection;

/// One compact operation supported by the pinned interpreter.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PackedOpcode {
    /// Execute the original instruction through its canonical owner.
    ColdIr = 0,
    /// An explicit source label, retaining exact resume coordinates.
    Label = 1,
    /// An explicit source line, retaining exact coverage coordinates.
    Line = 2,
    /// Copy between X registers.
    MoveXX = 3,
    /// Copy from an X register to a Y register.
    MoveXY = 4,
    /// Copy from a Y register to an X register.
    MoveYX = 5,
    /// Copy between Y registers.
    MoveYY = 6,
}

/// An eight-byte runtime instruction. Construction stays in the compiler.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PackedInsn(u64);

impl PackedInsn {
    fn registers(opcode: PackedOpcode, source: u16, destination: u16) -> Self {
        Self(opcode as u64 | (u64::from(source) << 16) | (u64::from(destination) << 32))
    }

    /// Decode the operation without accessing the portable instruction enum.
    #[must_use]
    #[inline]
    pub fn opcode(self) -> PackedOpcode {
        match self.0 as u8 {
            1 => PackedOpcode::Label,
            2 => PackedOpcode::Line,
            3 => PackedOpcode::MoveXX,
            4 => PackedOpcode::MoveXY,
            5 => PackedOpcode::MoveYX,
            6 => PackedOpcode::MoveYY,
            _ => PackedOpcode::ColdIr,
        }
    }

    /// Source register index for a register move.
    #[must_use]
    #[inline]
    pub fn source(self) -> usize {
        usize::from((self.0 >> 16) as u16)
    }

    /// Destination register index for a register move.
    #[must_use]
    #[inline]
    pub fn destination(self) -> usize {
        usize::from((self.0 >> 32) as u16)
    }

    #[inline]
    fn function_index(self) -> Option<usize> {
        let index = (self.0 >> 16) as u32;
        (self.opcode() == PackedOpcode::Label && index != u32::MAX).then_some(index as usize)
    }
}

/// Generation-local runtime stream and per-function nomination refusals.
///
/// Each word initially keeps its original IR coordinate, including markers.
/// Unsupported operations and all service boundaries retain the original IR.
/// Refusal bits describe only a built-in product's settled source rejection;
/// they are not readiness, execution permission or a generic interpreter mode.
#[doc(hidden)]
pub struct ActivatedBytecode {
    instructions: Box<[PackedInsn]>,
    nomination_refusals: Box<[AtomicU8]>,
}

#[inline]
fn product_bit(product: NativeExecutionProduct) -> u8 {
    match product {
        NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22 => 1,
        NativeExecutionProduct::ScopedTermControlAbi30 => 2,
        NativeExecutionProduct::ScopedTransactionAbi35
        | NativeExecutionProduct::LegacyOwningAbi12 => 0,
    }
}

impl ActivatedBytecode {
    pub(super) fn compile(
        module: &DreamModule,
    ) -> Result<Self, ActivatedExecutionModuleBuildRejection> {
        let allocation = || ActivatedExecutionModuleBuildRejection::Allocation;
        let mut heads = HashMap::new();
        heads
            .try_reserve(module.functions.len())
            .map_err(|_| allocation())?;
        for (index, function) in module.functions.iter().enumerate() {
            if let Ok(index) = u32::try_from(index)
                && index != u32::MAX
            {
                heads.insert(function.entry, index);
            }
        }
        let mut instructions = Vec::new();
        instructions
            .try_reserve_exact(module.instructions.len())
            .map_err(|_| allocation())?;
        for instruction in &module.instructions {
            let packed = match instruction {
                Instruction::Label { n } => PackedInsn(
                    PackedOpcode::Label as u64
                        | (u64::from(
                            heads
                                .get(&dreamvm_ir::Label(*n))
                                .copied()
                                .unwrap_or(u32::MAX),
                        ) << 16),
                ),
                Instruction::Line { .. } => PackedInsn(PackedOpcode::Line as u64),
                Instruction::Move {
                    src: Operand::Register(source),
                    dst,
                } => {
                    let (opcode, source, destination) = match (*source, *dst) {
                        (Register::X(source), Register::X(destination)) => {
                            (PackedOpcode::MoveXX, source, destination)
                        }
                        (Register::X(source), Register::Y(destination)) => {
                            (PackedOpcode::MoveXY, source, destination)
                        }
                        (Register::Y(source), Register::X(destination)) => {
                            (PackedOpcode::MoveYX, source, destination)
                        }
                        (Register::Y(source), Register::Y(destination)) => {
                            (PackedOpcode::MoveYY, source, destination)
                        }
                    };
                    PackedInsn::registers(opcode, source, destination)
                }
                _ => PackedInsn(PackedOpcode::ColdIr as u64),
            };
            instructions.push(packed);
        }
        let mut nomination_refusals = Vec::new();
        nomination_refusals
            .try_reserve_exact(module.functions.len())
            .map_err(|_| allocation())?;
        nomination_refusals.resize_with(module.functions.len(), || AtomicU8::new(0));
        Ok(Self {
            instructions: instructions.into_boxed_slice(),
            nomination_refusals: nomination_refusals.into_boxed_slice(),
        })
    }

    /// Fetch the compact instruction at an original canonical IR offset.
    #[must_use]
    #[inline]
    pub fn instruction(&self, ir_ip: usize) -> Option<PackedInsn> {
        self.instructions.get(ir_ip).copied()
    }

    #[inline]
    pub(super) fn nomination_is_refused(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        product: NativeExecutionProduct,
    ) -> bool {
        self.refusal_slot(module, entry_ip, arity)
            .is_some_and(|slot| slot.load(Ordering::Relaxed) & product_bit(product) != 0)
    }

    pub(super) fn record_nomination_refusal(
        &self,
        module: &DreamModule,
        entry_ip: usize,
        arity: u32,
        product: NativeExecutionProduct,
    ) {
        if let Some(slot) = self.refusal_slot(module, entry_ip, arity) {
            slot.fetch_or(product_bit(product), Ordering::Relaxed);
        }
    }

    #[inline]
    fn refusal_slot(&self, module: &DreamModule, entry_ip: usize, arity: u32) -> Option<&AtomicU8> {
        let index = self.instructions.get(entry_ip)?.function_index()?;
        let function = module.functions.get(index)?;
        if function.arity != arity || module.label_offsets.get(&function.entry) != Some(&entry_ip) {
            return None;
        }
        self.nomination_refusals.get(index)
    }
}
