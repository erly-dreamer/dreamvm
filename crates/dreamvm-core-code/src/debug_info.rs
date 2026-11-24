//! Debug information types and `"DbgB"` chunk decoding re-exported from
//! [`erly_beam`].

pub use erly_beam::{
    AtomOrBinary, BeamDebugCall, BeamDebugInfo, BeamDebugItem, BeamFrameSize, BeamVarMapping,
    BeamVarName, BeamVarValue, DebugInfoChunkError, DebugInfoEntry, RawAtomOrBinary, RawCall,
    RawDebugInfo, RawDebugItem, RawFrameSize, RawVarMapping, RawVarName, RawVarValue,
    debug_info_entries, decode_dbgb_chunk,
};
