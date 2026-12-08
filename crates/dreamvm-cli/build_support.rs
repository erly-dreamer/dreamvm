//! Testable support for the `dreamvm-cli` build script's workspace source archive.
#![allow(dead_code)]

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Workspace manifests every archive must carry: without them the extracted bundle is not a
/// buildable Cargo workspace, so their absence fails the build instead of shrinking the archive.
const REQUIRED_TOP_LEVEL_FILES: &[&str] = &["Cargo.toml", "Cargo.lock"];

const TOP_LEVEL_FILES: &[&str] = &[
    "LICENSE",
    "NOTICE",
    "otp-matrix.toml",
    "rust-toolchain.toml",
    "docs/reference/beam-compat-matrix.md",
];

const TOP_LEVEL_TREES_OR_FILES: &[&str] = &["mise.toml", "licenses", "crates"];

/// Emit Cargo `rerun-if-changed` directives over the included DREAM monorepo
/// inputs while building a deterministic content stamp (`script_hash` plus the
/// sorted list of `(archive_path, byte_len, sha256_hex)`).
pub(crate) fn emit_source_rerun_and_stamp(
    script_hash: u64,
    dream_root: &Path,
) -> std::io::Result<String> {
    let mut files = Vec::new();
    collect_workspace_inputs(dream_root, "dreamvm", true, &mut files)?;

    let mut stamp = format!("embedded-source-v3\n{script_hash:016x}\n");
    for (archive_path, file) in files {
        let (len, digest) = sha256_file(&file)?;
        let _ = write!(stamp, "{archive_path}\t{len}\t");
        for byte in digest {
            let _ = write!(stamp, "{byte:02x}");
        }
        stamp.push('\n');
    }
    Ok(stamp)
}

pub(crate) fn pack_source_workspace(dream_root: &Path) -> std::io::Result<Vec<u8>> {
    let mut files = Vec::new();
    collect_workspace_inputs(dream_root, "dreamvm", false, &mut files)?;

    let mut buf = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (archive_path, file) in files {
            zip.start_file(archive_path, opts)?;
            zip.write_all(&std::fs::read(file)?)?;
        }
        zip.finish()?;
    }
    Ok(buf)
}

fn collect_workspace_inputs(
    root: &Path,
    archive_root: &str,
    emit_rerun: bool,
    out: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    for name in REQUIRED_TOP_LEVEL_FILES {
        let path = root.join(name);
        if !is_file(&path)? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "workspace manifest {} is missing; the embedded source archive needs it",
                    path.display()
                ),
            ));
        }
        record_source_file(root, archive_root, &path, emit_rerun, out);
    }
    for name in TOP_LEVEL_FILES {
        let path = root.join(name);
        if is_file(&path)? {
            record_source_file(root, archive_root, &path, emit_rerun, out);
        }
    }
    for name in TOP_LEVEL_TREES_OR_FILES {
        let path = root.join(name);
        if is_dir(&path)? {
            collect_source_tree(root, archive_root, &path, emit_rerun, out)?;
        } else if is_file(&path)? {
            record_source_file(root, archive_root, &path, emit_rerun, out);
        }
    }
    Ok(())
}

/// `Path::is_file` without hiding permission or I/O errors: only a missing path is `false`.
fn is_file(path: &Path) -> std::io::Result<bool> {
    metadata_if_present(path).map(|meta| meta.is_some_and(|meta| meta.is_file()))
}

fn is_dir(path: &Path) -> std::io::Result<bool> {
    metadata_if_present(path).map(|meta| meta.is_some_and(|meta| meta.is_dir()))
}

fn metadata_if_present(path: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn collect_source_tree(
    root: &Path,
    archive_root: &str,
    dir: &Path,
    emit_rerun: bool,
    out: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    if emit_rerun {
        println!("cargo:rerun-if-changed={}", dir.display());
    }
    for entry in sorted_dir(dir)? {
        if entry.is_dir() {
            if is_crate_development_dir(root, &entry) {
                continue;
            }
            collect_source_tree(root, archive_root, &entry, emit_rerun, out)?;
        } else if entry.is_file()
            && !entry.file_name().is_some_and(|name| {
                let name = name.as_encoded_bytes();
                name == b"erl_crash.dump" || name.starts_with(b"erl_crash.dump.")
            })
        {
            record_source_file(root, archive_root, &entry, emit_rerun, out);
        }
    }
    Ok(())
}

/// The embedded bundle is a compilation source distribution, not a developer
/// checkout. Test suites, examples, and fuzz corpora are intentionally left
/// out; normal crate sources, declared benches, fixtures, licenses, and
/// build-script inputs remain so every `Cargo.toml` target resolves cleanly.
fn is_crate_development_dir(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() != 3 || parts[0].as_os_str() != "crates" {
        return false;
    }
    matches!(
        parts[2].as_os_str().to_str(),
        Some("tests" | "examples" | "fuzz")
    )
}

fn record_source_file(
    root: &Path,
    archive_root: &str,
    file: &Path,
    emit_rerun: bool,
    out: &mut Vec<(String, PathBuf)>,
) {
    if emit_rerun {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    let rel = file
        .strip_prefix(root)
        .expect("source file is under workspace root")
        .to_string_lossy()
        .replace('\\', "/");
    out.push((format!("{archive_root}/{rel}"), file.to_path_buf()));
}

fn sorted_dir(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        entries.push(entry?.path());
    }
    entries.sort();
    Ok(entries)
}

fn sha256_file(path: &Path) -> std::io::Result<(u64, [u8; 32])> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256State::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buf[..read]);
    }
    Ok((total, hasher.finalize()))
}

struct Sha256State {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256State {
    const H0: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_bytes += input.len() as u64;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        let (blocks, rest) = input.as_chunks::<64>();
        for block in blocks {
            self.compress(block);
        }
        if !rest.is_empty() {
            self.buf[..rest.len()].copy_from_slice(rest);
            self.buf_len = rest.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_bytes * 8;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *slot = word.to_be_bytes();
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (word, bytes) in w[..16].iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&k, &word) in Self::K.iter().zip(&w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("fixture parent")).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn source_tree_skips_crash_dump_with_non_utf8_suffix() {
        use std::os::unix::ffi::OsStrExt as _;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let name = std::ffi::OsStr::from_bytes(b"erl_crash.dump.\xff");
        write_fixture(&root.join(name), b"dump");
        let mut files = Vec::new();
        collect_source_tree(root, "dreamvm", root, false, &mut files).unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn sha256_state_matches_sha2_across_block_boundaries() {
        use sha2::{Digest, Sha256};

        for len in [0usize, 1, 3, 55, 56, 63, 64, 65, 119, 128, 1024, 20_000] {
            let payload: Vec<u8> = (0..len)
                .map(|idx| ((idx.wrapping_mul(31)).wrapping_add(7)) as u8)
                .collect();
            let mut state = Sha256State::new();
            for chunk in payload.chunks(37) {
                state.update(chunk);
            }
            let expected: [u8; 32] = Sha256::digest(&payload).into();
            assert_eq!(state.finalize(), expected, "sha256 mismatch at len={len}");
        }
    }

    #[test]
    fn source_stamp_tracks_script_hash_and_included_file_changes() {
        let temp = tempfile::tempdir().unwrap();
        let dream = temp.path().join("dreamvm");
        write_fixture(&dream.join("Cargo.toml"), b"[workspace]\n");
        write_fixture(&dream.join("Cargo.lock"), b"version = 4\n");
        write_fixture(
            &dream.join("crates/example/src/lib.rs"),
            b"pub fn run() {}\n",
        );

        let first = emit_source_rerun_and_stamp(42, &dream).unwrap();
        let second = emit_source_rerun_and_stamp(42, &dream).unwrap();
        assert_eq!(first, second);
        assert_ne!(first, emit_source_rerun_and_stamp(43, &dream).unwrap());

        // Equal-byte-length edit must still change the content-hashed stamp even
        // within a coarse filesystem mtime tick or mtime-preserving copy.
        let lib_rs = dream.join("crates/example/src/lib.rs");
        let original_mtime = std::fs::metadata(&lib_rs).unwrap().modified().unwrap();
        write_fixture(&lib_rs, b"pub fn bar() {}\n");
        std::fs::File::options()
            .write(true)
            .open(&lib_rs)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        let same_len_edit = emit_source_rerun_and_stamp(42, &dream).unwrap();
        assert_ne!(first, same_len_edit);

        write_fixture(&lib_rs, b"pub fn run() { let _ = 1; }\n");
        assert_ne!(
            same_len_edit,
            emit_source_rerun_and_stamp(42, &dream).unwrap()
        );
    }
}
