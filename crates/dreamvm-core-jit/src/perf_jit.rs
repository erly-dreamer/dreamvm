#![forbid(unsafe_code)]

//! Standard `perf-<pid>.map` and Linux `perf inject --jit` (`jitdump`) symbol and
//! `.beam` `Line`-chunk source-line emission (`#![forbid(unsafe_code)]`).
//!
//! When profiling is disabled, `JitCompiler` checks its optional profiler handle and the
//! process-global `OnceLock` (`DREAMVM_PERF_MAP` / `DREAMVM_JITDUMP`) and skips all symbol
//! formatting and I/O. The `jitdump` sink writes the `jitdump` v1 binary stream directly to disk
//! without creating an executable `mmap` discovery marker on the dump file (preserving
//! `#![forbid(unsafe_code)]` and W^X). Callers that want a terminal `JIT_CODE_CLOSE` record invoke
//! [`PerfJitProfiler::write_close`] explicitly.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// `jitdump` v1 little-endian magic (`"JiTD"` = `0x4A695444`).
pub const JITDUMP_MAGIC: u32 = 0x4A69_5444;
/// `jitdump` format version (`1`).
pub const JITDUMP_VERSION: u32 = 1;
/// `sizeof(struct jitheader)` on 64-bit targets (`40` bytes).
pub const JITDUMP_HEADER_SIZE: u32 = 40;

/// `enum jit_record_type` record IDs (`tools/perf/util/jitdump.h`).
pub const JIT_CODE_LOAD: u32 = 0;
pub const JIT_CODE_MOVE: u32 = 1;
pub const JIT_CODE_DEBUG_INFO: u32 = 2;
pub const JIT_CODE_CLOSE: u32 = 3;

/// ELF `e_machine` identifier written into `jitheader.elf_mach`.
pub const fn host_elf_mach() -> u32 {
    if cfg!(target_arch = "x86_64") {
        62 // EM_X86_64
    } else if cfg!(target_arch = "aarch64") {
        183 // EM_AARCH64
    } else if cfg!(target_arch = "riscv64") {
        243 // EM_RISCV
    } else {
        0
    }
}

/// One native-offset-to-`.beam`-`Line` mapping inside a JIT-compiled function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerfLineEntry {
    /// Byte offset relative to the start of the function's machine code.
    pub code_offset: u32,
    /// Source file path from `CodeModule::line_files` (`.erl`, `.ex`, `.gleam`, ...).
    pub file: String,
    /// 1-based line number from `CodeModule::line_spans`.
    pub line: u32,
}

/// Metadata for a single JIT-compiled function emitted to `perf-<pid>.map` / `jitdump`.
#[derive(Clone, Debug)]
pub struct PerfSymbolRecord {
    /// Virtual RX start address (`SealedNativeArtifact` entry + function offset).
    pub code_addr: u64,
    /// Symbol name (`beam:<module>:<function>/<arity>`).
    pub symbol: String,
    /// Raw native machine code bytes of this function.
    pub code_bytes: Vec<u8>,
    /// Sorted `.beam` `Line`-chunk debug entries within `0..code_bytes.len()`.
    pub debug_lines: Vec<PerfLineEntry>,
}

/// Parsed view of a `jitdump` record for deterministic self-verification in tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedJitdumpRecord {
    DebugInfo {
        code_addr: u64,
        entries: Vec<(u64, i32, i32, String)>,
    },
    CodeLoad {
        pid: u32,
        tid: u32,
        vma: u64,
        code_addr: u64,
        code_index: u64,
        symbol: String,
        code_bytes: Vec<u8>,
    },
    Close,
}

/// Parsed `jitdump` header + ordered records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedJitdump {
    pub magic: u32,
    pub version: u32,
    pub elf_mach: u32,
    pub pid: u32,
    pub records: Vec<ParsedJitdumpRecord>,
}

/// Sink writing `perf-<pid>.map` text ranges and/or Linux `jitdump` v1 records.
pub struct PerfJitProfiler {
    perf_map: Option<BufWriter<File>>,
    jitdump: Option<BufWriter<File>>,
    epoch: Instant,
    pid: u32,
    next_code_index: u64,
}

#[cfg(target_os = "linux")]
fn current_tid(fallback_pid: u32) -> u32 {
    thread_local! {
        static CACHED_TID: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    }
    CACHED_TID.with(|cell| {
        let cached = cell.get();
        if cached != 0 {
            return cached;
        }
        let tid = std::fs::read_link("/proc/thread-self")
            .ok()
            .and_then(|target| {
                target
                    .file_name()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u32>().ok())
            })
            .filter(|&id| id != 0)
            .unwrap_or(fallback_pid);
        cell.set(tid);
        tid
    })
}

#[cfg(not(target_os = "linux"))]
#[inline]
fn current_tid(fallback_pid: u32) -> u32 {
    fallback_pid
}

impl PerfJitProfiler {
    /// Opens a profiler writing to `perf_map_path` and/or `jitdump_path` (`jitheader` written
    /// immediately).
    ///
    /// This `#![forbid(unsafe_code)]` file-only writer does not `mmap` the dump file for Linux
    /// `perf record` auto-discovery, and records timestamps as elapsed nanoseconds since profiler
    /// creation (`0` in `jitheader`).
    pub fn open(
        perf_map_path: Option<&Path>,
        jitdump_path: Option<&Path>,
    ) -> std::io::Result<Self> {
        let pid = std::process::id();
        let epoch = Instant::now();
        let perf_map = match perf_map_path {
            Some(p) => {
                if let Some(parent) = p.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                let f = OpenOptions::new().create(true).append(true).open(p)?;
                Some(BufWriter::new(f))
            }
            None => None,
        };
        let jitdump = match jitdump_path {
            Some(p) => {
                if let Some(parent) = p.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                let f = File::create(p)?;
                let mut w = BufWriter::new(f);
                write_jitdump_header(&mut w, pid, 0)?;
                w.flush()?;
                Some(w)
            }
            None => None,
        };
        Ok(Self {
            perf_map,
            jitdump,
            epoch,
            pid,
            next_code_index: 0,
        })
    }

    #[inline]
    fn now_ns(&self) -> u64 {
        let nanos = self.epoch.elapsed().as_nanos();
        u64::try_from(nanos).unwrap_or(u64::MAX)
    }

    /// Emits `record` to `perf-<pid>.map` and/or `jitdump` (emitting `JIT_CODE_DEBUG_INFO`
    /// immediately before `JIT_CODE_LOAD` as required by `perf inject --jit`).
    ///
    /// Returns [`std::io::ErrorKind::InvalidInput`] without writing partial output or advancing
    /// the binary `code_index` if an encoded `jitdump` record exceeds `u32::MAX` bytes.
    pub fn emit_symbol(&mut self, record: &PerfSymbolRecord) -> std::io::Result<()> {
        if record.code_bytes.is_empty() {
            return Ok(());
        }
        let dump_sizes = if self.jitdump.is_some() {
            let debug_size = if record.debug_lines.is_empty() {
                None
            } else {
                Some(encoded_debug_info_size(&record.debug_lines)?)
            };
            let load_size = encoded_code_load_size(&record.symbol, record.code_bytes.len())?;
            Some((debug_size, load_size))
        } else {
            None
        };
        if let Some(map_w) = &mut self.perf_map {
            writeln!(
                map_w,
                "{:x} {:x} {}",
                record.code_addr,
                record.code_bytes.len(),
                record.symbol
            )?;
            map_w.flush()?;
        }
        let ts = self.now_ns();
        let pid = self.pid;
        let tid = current_tid(pid);
        let code_index = self.next_code_index;
        if let (Some(dump_w), Some((debug_size, load_size))) = (&mut self.jitdump, dump_sizes) {
            if let Some(total_u32) = debug_size {
                write_debug_info_record(
                    dump_w,
                    total_u32,
                    ts,
                    record.code_addr,
                    &record.debug_lines,
                )?;
            }
            write_code_load_record(
                dump_w,
                load_size,
                ts,
                pid,
                tid,
                code_index,
                record.code_addr,
                &record.symbol,
                &record.code_bytes,
            )?;
            dump_w.flush()?;
            self.next_code_index = code_index.wrapping_add(1);
        }
        Ok(())
    }

    /// Appends a `JIT_CODE_CLOSE` sentinel record to the `jitdump` stream if active.
    pub fn write_close(&mut self) -> std::io::Result<()> {
        let ts = self.now_ns();
        if let Some(dump_w) = &mut self.jitdump {
            dump_w.write_all(&JIT_CODE_CLOSE.to_le_bytes())?;
            dump_w.write_all(&16u32.to_le_bytes())?;
            dump_w.write_all(&ts.to_le_bytes())?;
            dump_w.flush()?;
        }
        Ok(())
    }
}

fn write_jitdump_header(w: &mut impl Write, pid: u32, timestamp: u64) -> std::io::Result<()> {
    w.write_all(&JITDUMP_MAGIC.to_le_bytes())?;
    w.write_all(&JITDUMP_VERSION.to_le_bytes())?;
    w.write_all(&JITDUMP_HEADER_SIZE.to_le_bytes())?;
    w.write_all(&host_elf_mach().to_le_bytes())?;
    w.write_all(&0u32.to_le_bytes())?; // pad1
    w.write_all(&pid.to_le_bytes())?;
    w.write_all(&timestamp.to_le_bytes())?;
    w.write_all(&0u64.to_le_bytes())?; // flags
    Ok(())
}

fn sanitize_cstr_bytes(s: &str) -> &[u8] {
    match s.as_bytes().iter().position(|&b| b == 0) {
        Some(pos) => &s.as_bytes()[..pos],
        None => s.as_bytes(),
    }
}

fn encoded_debug_info_size(entries: &[PerfLineEntry]) -> std::io::Result<u32> {
    // Prefix (16 B) + code_addr (8 B) + nr_entry (8 B) = 32 B + sum(8 + 4 + 4 + file.len() + 1)
    let mut total_size: usize = 32;
    for e in entries {
        let fname = sanitize_cstr_bytes(&e.file);
        let entry_len = 16usize
            .checked_add(fname.len())
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "JIT_CODE_DEBUG_INFO record size overflows usize",
                )
            })?;
        total_size = total_size.checked_add(entry_len).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "JIT_CODE_DEBUG_INFO record size overflows usize",
            )
        })?;
    }
    u32::try_from(total_size).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("JIT_CODE_DEBUG_INFO record size {total_size} exceeds u32::MAX"),
        )
    })
}

fn encoded_code_load_size(symbol: &str, code_len: usize) -> std::io::Result<u32> {
    // Prefix (16 B) + pid (4) + tid (4) + vma (8) + code_addr (8) + code_size (8) + code_index (8) = 56 B
    let sym = sanitize_cstr_bytes(symbol);
    let total_size = 56usize
        .checked_add(sym.len())
        .and_then(|n| n.checked_add(1))
        .and_then(|n| n.checked_add(code_len))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "JIT_CODE_LOAD record size overflows usize",
            )
        })?;
    u32::try_from(total_size).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("JIT_CODE_LOAD record size {total_size} exceeds u32::MAX"),
        )
    })
}

fn write_debug_info_record(
    w: &mut impl Write,
    total_u32: u32,
    timestamp: u64,
    code_addr: u64,
    entries: &[PerfLineEntry],
) -> std::io::Result<()> {
    w.write_all(&JIT_CODE_DEBUG_INFO.to_le_bytes())?;
    w.write_all(&total_u32.to_le_bytes())?;
    w.write_all(&timestamp.to_le_bytes())?;
    w.write_all(&code_addr.to_le_bytes())?;
    w.write_all(&(entries.len() as u64).to_le_bytes())?;
    for e in entries {
        let addr = code_addr.wrapping_add(u64::from(e.code_offset));
        let lineno = i32::try_from(e.line).unwrap_or(i32::MAX);
        let fname = sanitize_cstr_bytes(&e.file);
        w.write_all(&addr.to_le_bytes())?;
        w.write_all(&lineno.to_le_bytes())?;
        w.write_all(&0i32.to_le_bytes())?; // discrim
        w.write_all(fname)?;
        w.write_all(&[0u8])?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_code_load_record(
    w: &mut impl Write,
    total_u32: u32,
    timestamp: u64,
    pid: u32,
    tid: u32,
    code_index: u64,
    code_addr: u64,
    symbol: &str,
    code_bytes: &[u8],
) -> std::io::Result<()> {
    let sym = sanitize_cstr_bytes(symbol);
    w.write_all(&JIT_CODE_LOAD.to_le_bytes())?;
    w.write_all(&total_u32.to_le_bytes())?;
    w.write_all(&timestamp.to_le_bytes())?;
    w.write_all(&pid.to_le_bytes())?;
    w.write_all(&tid.to_le_bytes())?;
    w.write_all(&code_addr.to_le_bytes())?; // vma
    w.write_all(&code_addr.to_le_bytes())?; // code_addr
    w.write_all(&(code_bytes.len() as u64).to_le_bytes())?;
    w.write_all(&code_index.to_le_bytes())?;
    w.write_all(sym)?;
    w.write_all(&[0u8])?;
    w.write_all(code_bytes)?;
    Ok(())
}

fn parse_env_path(var_name: &str, default_path: impl FnOnce(u32) -> PathBuf) -> Option<PathBuf> {
    let val = std::env::var(var_name).ok()?;
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        return None;
    }
    if trimmed == "1"
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("auto")
    {
        return Some(default_path(std::process::id()));
    }
    Some(PathBuf::from(trimmed))
}

/// Returns the process-global `DREAMVM_PERF_MAP` / `DREAMVM_JITDUMP` profiler when enabled
/// (`None` with a single `OnceLock` load when both env vars are unset/disabled).
pub fn global_perf_profiler() -> Option<&'static Mutex<PerfJitProfiler>> {
    static PROFILER: OnceLock<Option<Mutex<PerfJitProfiler>>> = OnceLock::new();
    PROFILER
        .get_or_init(|| {
            let map_path = parse_env_path("DREAMVM_PERF_MAP", |pid| {
                PathBuf::from(format!("/tmp/perf-{pid}.map"))
            });
            let dump_path = parse_env_path("DREAMVM_JITDUMP", |pid| {
                let dir = std::env::var_os("TMPDIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/tmp"));
                dir.join(format!("jit-{pid}.dump"))
            });
            if map_path.is_none() && dump_path.is_none() {
                return None;
            }
            PerfJitProfiler::open(map_path.as_deref(), dump_path.as_deref())
                .ok()
                .map(Mutex::new)
        })
        .as_ref()
}

/// Parses the `jitdump` v1 binary subset emitted by [`PerfJitProfiler`]
/// (`JIT_CODE_DEBUG_INFO`, `JIT_CODE_LOAD`, and optional header-only terminal `JIT_CODE_CLOSE`).
pub fn parse_jitdump_bytes(bytes: &[u8]) -> Result<ParsedJitdump, String> {
    if bytes.len() < JITDUMP_HEADER_SIZE as usize {
        return Err(format!(
            "jitdump shorter than 40-byte header ({} B)",
            bytes.len()
        ));
    }
    let read_u32 = |off: usize| -> Result<u32, String> {
        let s = bytes
            .get(off..off + 4)
            .ok_or_else(|| format!("truncated u32 at {off}"))?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_i32 = |off: usize| -> Result<i32, String> {
        let s = bytes
            .get(off..off + 4)
            .ok_or_else(|| format!("truncated i32 at {off}"))?;
        Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let read_u64 = |off: usize| -> Result<u64, String> {
        let s = bytes
            .get(off..off + 8)
            .ok_or_else(|| format!("truncated u64 at {off}"))?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    };

    let magic = read_u32(0)?;
    if magic != JITDUMP_MAGIC {
        return Err(format!("bad jitdump magic {magic:#x}"));
    }
    let version = read_u32(4)?;
    if version != JITDUMP_VERSION {
        return Err(format!(
            "unsupported jitdump version {version} (expected {JITDUMP_VERSION})"
        ));
    }
    let hdr_size = read_u32(8)? as usize;
    if hdr_size < JITDUMP_HEADER_SIZE as usize || hdr_size > bytes.len() {
        return Err(format!("invalid header size {hdr_size}"));
    }
    let elf_mach = read_u32(12)?;
    let pid = read_u32(20)?;

    let mut pos = hdr_size;
    let mut records = Vec::new();
    while pos < bytes.len() {
        if pos + 16 > bytes.len() {
            return Err(format!("truncated record prefix at {pos}"));
        }
        let rec_id = read_u32(pos)?;
        let rec_size = read_u32(pos + 4)? as usize;
        if rec_size < 16 || pos + rec_size > bytes.len() {
            return Err(format!("invalid record size {rec_size} at {pos}"));
        }
        let rec_end = pos + rec_size;
        match rec_id {
            JIT_CODE_DEBUG_INFO => {
                if pos + 32 > rec_end {
                    return Err("truncated JIT_CODE_DEBUG_INFO".to_owned());
                }
                let code_addr = read_u64(pos + 16)?;
                let nr_u64 = read_u64(pos + 24)?;
                let nr_entry = usize::try_from(nr_u64)
                    .map_err(|_| format!("JIT_CODE_DEBUG_INFO nr_entry overflow ({nr_u64})"))?;
                let mut cur = pos + 32;
                // Minimum debug_entry is 16 B (`addr` + `lineno` + `discrim`) + 1 NUL byte = 17 B.
                if nr_entry > (rec_end - cur) / 17 {
                    return Err(format!(
                        "JIT_CODE_DEBUG_INFO nr_entry ({nr_entry}) exceeds remaining record bytes ({})",
                        rec_end - cur
                    ));
                }
                let mut entries = Vec::with_capacity(nr_entry);
                for _ in 0..nr_entry {
                    if cur + 16 >= rec_end {
                        return Err("truncated debug_entry".to_owned());
                    }
                    let addr = read_u64(cur)?;
                    let lineno = read_i32(cur + 8)?;
                    let discrim = read_i32(cur + 12)?;
                    cur += 16;
                    let nul = bytes[cur..rec_end]
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or_else(|| "unterminated filename in debug_entry".to_owned())?;
                    let fname = String::from_utf8_lossy(&bytes[cur..cur + nul]).into_owned();
                    cur += nul + 1;
                    entries.push((addr, lineno, discrim, fname));
                }
                if cur != rec_end {
                    return Err(format!("debug_info size mismatch: cur={cur} end={rec_end}"));
                }
                records.push(ParsedJitdumpRecord::DebugInfo { code_addr, entries });
            }
            JIT_CODE_LOAD => {
                if pos + 56 >= rec_end {
                    return Err("truncated JIT_CODE_LOAD".to_owned());
                }
                let l_pid = read_u32(pos + 16)?;
                let l_tid = read_u32(pos + 20)?;
                let vma = read_u64(pos + 24)?;
                let code_addr = read_u64(pos + 32)?;
                let code_size_u64 = read_u64(pos + 40)?;
                let code_size = usize::try_from(code_size_u64)
                    .map_err(|_| format!("JIT_CODE_LOAD code_size overflow ({code_size_u64})"))?;
                let code_index = read_u64(pos + 48)?;
                let sym_start = pos + 56;
                let nul = bytes[sym_start..rec_end]
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(|| "unterminated symbol in JIT_CODE_LOAD".to_owned())?;
                let symbol =
                    String::from_utf8_lossy(&bytes[sym_start..sym_start + nul]).into_owned();
                let code_start = sym_start + nul + 1;
                if rec_end - code_start != code_size {
                    return Err(format!(
                        "JIT_CODE_LOAD code size mismatch: start={code_start} size={code_size} end={rec_end}"
                    ));
                }
                records.push(ParsedJitdumpRecord::CodeLoad {
                    pid: l_pid,
                    tid: l_tid,
                    vma,
                    code_addr,
                    code_index,
                    symbol,
                    code_bytes: bytes[code_start..rec_end].to_vec(),
                });
            }
            JIT_CODE_CLOSE => {
                if rec_size != 16 {
                    return Err(format!(
                        "invalid JIT_CODE_CLOSE size {rec_size} (expected 16)"
                    ));
                }
                if rec_end != bytes.len() {
                    return Err(format!("trailing bytes after JIT_CODE_CLOSE at {rec_end}"));
                }
                records.push(ParsedJitdumpRecord::Close);
            }
            other => {
                return Err(format!("unexpected jitdump record id {other}"));
            }
        }
        pos = rec_end;
    }

    Ok(ParsedJitdump {
        magic,
        version,
        elf_mach,
        pid,
        records,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_header() -> Vec<u8> {
        let mut buf = Vec::new();
        write_jitdump_header(&mut buf, 42, 0).unwrap();
        buf
    }

    #[test]
    fn parse_jitdump_rejects_oversized_nr_entry_without_allocating() {
        let mut buf = valid_header();
        let rec_size: u32 = 32;
        buf.extend_from_slice(&JIT_CODE_DEBUG_INFO.to_le_bytes());
        buf.extend_from_slice(&rec_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // timestamp
        buf.extend_from_slice(&0x1000u64.to_le_bytes()); // code_addr
        buf.extend_from_slice(&u64::MAX.to_le_bytes()); // nr_entry
        let err = parse_jitdump_bytes(&buf).unwrap_err();
        assert!(
            err.contains("nr_entry"),
            "expected nr_entry bounds rejection, got: {err}"
        );
    }

    #[test]
    fn parse_jitdump_rejects_overflowing_code_size_safely() {
        let mut buf = valid_header();
        // 56-byte fixed header + "f\0" (2 B) = 58 B
        let rec_size: u32 = 58;
        buf.extend_from_slice(&JIT_CODE_LOAD.to_le_bytes());
        buf.extend_from_slice(&rec_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // timestamp
        buf.extend_from_slice(&42u32.to_le_bytes()); // pid
        buf.extend_from_slice(&42u32.to_le_bytes()); // tid
        buf.extend_from_slice(&0x2000u64.to_le_bytes()); // vma
        buf.extend_from_slice(&0x2000u64.to_le_bytes()); // code_addr
        buf.extend_from_slice(&(usize::MAX as u64).to_le_bytes()); // code_size (would overflow `code_start + code_size`!)
        buf.extend_from_slice(&0u64.to_le_bytes()); // code_index
        buf.extend_from_slice(b"f\0");
        let err = parse_jitdump_bytes(&buf).unwrap_err();
        assert!(
            err.contains("size mismatch") || err.contains("overflow"),
            "expected overflow-safe code_size rejection, got: {err}"
        );
    }

    #[test]
    fn parse_jitdump_rejects_unsupported_version_and_invalid_close() {
        for bad_ver in [0u32, 2u32] {
            let mut buf = valid_header();
            buf[4..8].copy_from_slice(&bad_ver.to_le_bytes());
            let err = parse_jitdump_bytes(&buf).unwrap_err();
            assert!(
                err.contains("unsupported jitdump version"),
                "expected version rejection for v{bad_ver}, got: {err}"
            );
        }

        // Payload-bearing JIT_CODE_CLOSE must be rejected.
        let mut buf = valid_header();
        buf.extend_from_slice(&JIT_CODE_CLOSE.to_le_bytes());
        buf.extend_from_slice(&24u32.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        let err = parse_jitdump_bytes(&buf).unwrap_err();
        assert!(
            err.contains("JIT_CODE_CLOSE size"),
            "expected payload-bearing Close rejection, got: {err}"
        );

        // Trailing records after JIT_CODE_CLOSE must be rejected.
        let mut buf = valid_header();
        for _ in 0..2 {
            buf.extend_from_slice(&JIT_CODE_CLOSE.to_le_bytes());
            buf.extend_from_slice(&16u32.to_le_bytes());
            buf.extend_from_slice(&0u64.to_le_bytes());
        }
        let err = parse_jitdump_bytes(&buf).unwrap_err();
        assert!(
            err.contains("trailing bytes after JIT_CODE_CLOSE"),
            "expected trailing-record rejection after Close, got: {err}"
        );
    }

    #[test]
    fn encoded_record_size_rejects_u32_overflow() {
        let err = encoded_code_load_size("beam:m:f/0", usize::MAX).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        let over_u32 = (u32::MAX as usize).saturating_sub(10);
        let err = encoded_code_load_size("beam:m:f/0", over_u32).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn jitdump_records_generating_thread_tid_separately_from_pid() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dump_path = tmp.path().join("jit-tid.dump");
        let mut profiler = PerfJitProfiler::open(None, Some(&dump_path)).expect("open jitdump");

        let worker_tid = std::thread::spawn(move || {
            let tid = current_tid(std::process::id());
            profiler
                .emit_symbol(&PerfSymbolRecord {
                    code_addr: 0x4000,
                    symbol: "beam:worker:f/0".to_owned(),
                    code_bytes: vec![0x90, 0xC3],
                    debug_lines: vec![],
                })
                .expect("emit_symbol on worker thread");
            profiler.write_close().expect("write_close");
            tid
        })
        .join()
        .expect("join worker");

        let bytes = std::fs::read(&dump_path).expect("read jitdump");
        let parsed = parse_jitdump_bytes(&bytes).expect("parse valid jitdump");
        match parsed.records.first() {
            Some(ParsedJitdumpRecord::CodeLoad { pid, tid, .. }) => {
                assert_eq!(*pid, std::process::id());
                assert_eq!(*tid, worker_tid);
                #[cfg(target_os = "linux")]
                assert_ne!(
                    *tid, *pid,
                    "background thread CodeLoad must record worker TID, not process leader PID"
                );
            }
            other => panic!("expected CodeLoad record, got {other:?}"),
        }
    }
}
