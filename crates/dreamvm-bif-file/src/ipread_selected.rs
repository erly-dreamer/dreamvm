//! OTP's indirect positioned read, using the canonical file resource.

use std::sync::Arc;

use dreamvm_bif_traits::{BifArgs, NativeCall, NativeOutcome};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
use dreamvm_resources::native_trap::{BlockingSubmitError, trap_blocking_resume_future_with};
use dreamvm_term::RegionSetNumber;
use num_traits::ToPrimitive as _;

use crate::handles::{PrimFileHandle, selected_handle_from_resource};
use crate::trap::{FileReply, FileTrapTerminal, file_resume_recipe};

struct Seed;
struct Continuation {
    roots: [YieldingRootId; 3],
    handle: Option<Arc<PrimFileHandle>>,
    offset: Option<Option<RegionSetNumber>>,
    maximum: Option<Option<RegionSetNumber>>,
    admission_refused: bool,
}

impl YieldingBifSeed for Seed {
    fn root_seed_count(&self) -> usize {
        3
    }
    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index < 3).then_some(YieldingRootSeed::Argument(index))
    }
    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [handle, offset, maximum] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(Continuation {
            roots: [*handle, *offset, *maximum],
            handle: None,
            offset: None,
            maximum: None,
            admission_refused: false,
        }))
    }
}

impl YieldingBifContinuation for Continuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.admission_refused {
            context.raise_system_limit()?;
            return Ok(YieldingBifStep::Complete { reductions: 1 });
        }
        if self.handle.is_none() {
            let handle = context
                .resource_ref(self.roots[0])?
                .and_then(|reference| selected_handle_from_resource(&reference).ok());
            let Some(handle) = handle else {
                context.raise_error(&[], |builder, _| {
                    let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 1 });
            };
            self.handle = Some(handle);
        }
        if self.offset.is_none() {
            self.offset = Some(context.number(self.roots[1])?);
        }
        if self.maximum.is_none() {
            self.maximum = Some(context.number(self.roots[2])?);
        }
        let handle = self
            .handle
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let offset = self
            .offset
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        let maximum = self
            .maximum
            .take()
            .ok_or(YieldingResumeFailure::InvalidRoot)?;
        match trap_blocking_resume_future_with(
            move |token| indirect_read(handle, offset, maximum, token),
            file_resume_recipe,
            || file_resume_recipe(FileTrapTerminal::Return(FileReply::error_named("closed"))),
        ) {
            Ok(future) => Ok(YieldingBifStep::Trap {
                future,
                reductions: 1,
            }),
            Err(BlockingSubmitError::Saturated | BlockingSubmitError::Closed) => {
                self.admission_refused = true;
                context.raise_system_limit()?;
                Ok(YieldingBifStep::Complete { reductions: 1 })
            }
        }
    }
}

fn integer(value: &RegionSetNumber) -> Option<i64> {
    match value {
        RegionSetNumber::Small(value) => Some(*value),
        RegionSetNumber::BigInt(value) => value.to_i64(),
        RegionSetNumber::Float(_) => None,
    }
}

fn indirect_read(
    handle: Arc<PrimFileHandle>,
    offset: Option<RegionSetNumber>,
    maximum: Option<RegionSetNumber>,
    token: dreamvm_resources::CancelToken,
) -> FileTrapTerminal {
    let reply = |value| FileTrapTerminal::Return(value);
    let guard = handle
        .file_ref()
        .lock()
        .expect("file resource mutex poisoned in indirect read");
    if token.is_cancelled() {
        return reply(FileReply::error_named("closed"));
    }
    let Some(file) = guard.as_ref() else {
        return reply(FileReply::error_named("einval"));
    };
    // The NIF wrapper qualifies the live handle before inspecting numbers.
    let (Some(offset), Some(maximum)) = (offset, maximum) else {
        return FileTrapTerminal::RaiseBadarg;
    };
    let (Some(offset), Some(maximum)) = (integer(&offset), integer(&maximum)) else {
        return reply(FileReply::error_named("einval"));
    };
    if offset < 0 || maximum >= (1_i64 << 31) {
        return reply(FileReply::error_named("einval"));
    }
    let read = |buffer: &mut [u8], mut offset: u64| {
        let mut read = 0;
        while read < buffer.len() {
            if token.is_cancelled() {
                return Err(erly_symbols::Atom::known("closed"));
            }
            match file.read_at(&mut buffer[read..], offset) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(crate::errno::errno_to_atom(
                        rustix::io::Errno::from_io_error(&error).unwrap_or(rustix::io::Errno::IO),
                    ));
                }
                Ok(0) => break,
                Ok(count) => {
                    read += count;
                    offset += count as u64;
                }
            }
        }
        Ok(read)
    };
    let mut header = [0_u8; 8];
    match read(&mut header, offset as u64) {
        Ok(8) => {}
        Ok(_) => return reply(FileReply::atom("eof")),
        Err(reason) => return reply(FileReply::error(reason)),
    }
    // prim_file_nif.c converts both big-endian words to Uint32.
    let size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let pointer = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    if i64::from(size) > maximum {
        return reply(FileReply::atom("eof"));
    }
    let mut payload = Vec::new();
    if payload.try_reserve_exact(size as usize).is_err() {
        return reply(FileReply::error_named("enomem"));
    }
    payload.resize(size as usize, 0);
    let data = match read(&mut payload, u64::from(pointer)) {
        Ok(0) => FileReply::atom("eof"),
        Ok(count) => {
            payload.truncate(count);
            FileReply::binary(payload)
        }
        Err(reason) => return reply(FileReply::error(reason)),
    };
    reply(FileReply::ok_value(FileReply::tuple([
        FileReply::integer(size),
        FileReply::integer(pointer),
        data,
    ])))
}

/// Read a big-endian size/pointer header and its payload on the dirty-I/O pool.
#[dreamvm_bif_macro::bif(
    module = "prim_file",
    name = "ipread_s32bu_p32bu_nif",
    arity = 3,
    cost = 5,
    charge_owner = "continuation"
)]
pub fn ipread_selected<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(Seed))
}
