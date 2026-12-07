//! Drives a descriptor without a VM: a host whose port table and process
//! directory are never asked to deliver, a [`Ctx`] for one call, and a reader
//! that prints the messages the call queued as Erlang terms.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_actor::io_port_driver::{DirectoryIoTrapHost, PortTable};
use dreamvm_core_actor::kernel::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_heap::region::TrackedBinBox;
use dreamvm_core_word::{AtomTable, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE};
use rustix::net::{AddressFamily, SocketFlags, SocketType};

use super::{Ctx, Desc, InetHost, InetProto, STATE_CONNECTED, addr::Family};
use crate::port::core_port_host::CorePortAtoms;

/// The port every message names; it prints as `Port`.
pub(super) const PORT: RawWord = RawWord::port(7, 0);
/// The process making each call; it prints as `Caller`.
pub(super) const CALLER: RawWord = RawWord::pid(9, 0);

pub(super) struct Harness {
    pub(super) host: Arc<InetHost>,
}

impl Harness {
    pub(super) fn new() -> Self {
        Self::with_code(|| {})
    }

    /// A harness that runs `asked` whenever its code server is asked for.
    pub(super) fn with_code(asked: impl Fn() + Send + Sync + 'static) -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            2,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let port_atoms = CorePortAtoms::new(&atoms);
        let table = Arc::new(PortTable::new(
            16,
            65_536,
            port_atoms.noproc,
            port_atoms.closed,
        ));
        let trap = Arc::new(DirectoryIoTrapHost::new(dir, port_atoms.as_port_atom_ids()));
        let code = Arc::new(CodeServer::new());
        let host = InetHost::new(
            table,
            trap,
            atoms,
            Arc::new(move || {
                asked();
                Arc::clone(&code)
            }),
        );
        Self {
            host: Arc::new(host),
        }
    }

    /// A context for one call by [`CALLER`] on [`PORT`].
    pub(super) fn ctx(&self) -> Ctx<'_> {
        Ctx {
            host: &self.host,
            port: PORT,
            binary_io: true,
            caller: CALLER,
            sends: Vec::new(),
            pending_accepts: Vec::new(),
            held: None,
            exit: None,
            unbusy: false,
            finish_close: false,
            code: (self.host.code)(),
            denied: Vec::new(),
            released: None,
        }
    }

    /// The messages `cx` queued since the last call, as `To ! Message` lines;
    /// `To` is `owner` for the port's connected process.
    pub(super) fn take_messages(&self, cx: &mut Ctx<'_>) -> Vec<String> {
        std::mem::take(&mut cx.sends)
            .into_iter()
            .map(|(to, msg)| {
                let to = to.map_or_else(|| "owner".to_owned(), |pid| self.word(pid, &[], &[]));
                format!("{to} ! {}", self.render(&msg))
            })
            .collect()
    }

    pub(super) fn render(&self, msg: &DetachedTerm) -> String {
        match msg {
            DetachedTerm::Immediate(word) => self.word(*word, &[], &[]),
            DetachedTerm::Slab(slab) => self.word(slab.root, &slab.words, &slab.shared_bins),
            DetachedTerm::InlineWords { root, len, words } => {
                self.word(*root, &words[..usize::from(*len)], &[])
            }
        }
    }

    /// `word` within a message's `words`; a refc binary's bytes are in `bins`.
    fn word(&self, word: RawWord, words: &[RawWord], bins: &[Arc<TrackedBinBox>]) -> String {
        if word == PORT {
            return "Port".to_owned();
        }
        if word == CALLER {
            return "Caller".to_owned();
        }
        if word == RawWord::NIL {
            return "[]".to_owned();
        }
        if let Some(atom) = word.as_atom() {
            return self.host.atom_table.resolve(atom).unwrap_or_default();
        }
        if let Some(n) = word.as_small() {
            return n.to_string();
        }
        let at = word.ptr_index();
        match word.tag() {
            TAG_TUPLE => {
                let arity = RawWord::header_payload(words[at].0);
                let items: Vec<String> = words[at + 1..=at + arity]
                    .iter()
                    .map(|w| self.word(*w, words, bins))
                    .collect();
                format!("{{{}}}", items.join(","))
            }
            TAG_CONS => {
                let mut items = Vec::new();
                let mut cell = word;
                while cell.tag() == TAG_CONS {
                    items.push(self.word(words[cell.ptr_index()], words, bins));
                    cell = words[cell.ptr_index() + 1];
                }
                let tail = if cell == RawWord::NIL {
                    String::new()
                } else {
                    format!("|{}", self.word(cell, words, bins))
                };
                format!("[{}{tail}]", items.join(","))
            }
            TAG_BOXED => {
                let len = RawWord::header_payload(words[at].0);
                if words[at] == RawWord::refc_bin_header(len) {
                    return binary(&bins[words[at + 1].0 as usize]);
                }
                if words[at] == RawWord::big_int_header(false, 1) {
                    return words[at + 1].0.to_string();
                }
                assert_eq!(words[at], RawWord::heap_bin_header(len), "a binary");
                let bytes: Vec<u8> = (0..len)
                    .map(|i| (words[at + 1 + i / 8].0 >> (8 * (i % 8))) as u8)
                    .collect();
                binary(&bytes)
            }
            _ => format!("{word:?}"),
        }
    }
}

fn cloexec(fd: OwnedFd) -> rustix::io::Result<OwnedFd> {
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
    Ok(fd)
}

/// A blocking, close-on-exec socket. Apple hosts have no socket flags.
pub(super) fn socket(family: AddressFamily, kind: SocketType) -> rustix::io::Result<OwnedFd> {
    cloexec(rustix::net::socket(family, kind, None)?)
}

/// Two connected blocking, close-on-exec sockets.
pub(super) fn socketpair(
    family: AddressFamily,
    kind: SocketType,
) -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    let (a, b) = rustix::net::socketpair(family, kind, SocketFlags::empty(), None)?;
    Ok((cloexec(a)?, cloexec(b)?))
}

/// Two connected nonblocking stream sockets.
pub(super) fn nonblocking_stream_pair() -> (OwnedFd, OwnedFd) {
    let (a, b) = socketpair(AddressFamily::UNIX, SocketType::STREAM).expect("socketpair");
    for fd in [&a, &b] {
        rustix::io::ioctl_fionbio(fd, true).expect("nonblocking");
    }
    (a, b)
}

/// A connected TCP descriptor over one end of a nonblocking stream socket
/// pair, and the other end.
pub(super) fn connected() -> (Desc, OwnedFd) {
    let (ours, peer) = nonblocking_stream_pair();
    let mut desc = Desc::new(InetProto::Tcp);
    desc.install_socket(ours);
    desc.family = Some(Family::Local);
    desc.state = STATE_CONNECTED;
    (desc, peer)
}

/// The `port_command` data `prim_inet` sends for `payload`: the caller tag
/// (`term_to_binary(7)`) behind its length, then the data.
pub(super) fn command(payload: &[u8]) -> Vec<u8> {
    let tag = [131, 97, 7];
    let mut data = (tag.len() as u16).to_be_bytes().to_vec();
    data.extend_from_slice(&tag);
    data.extend_from_slice(payload);
    data
}

/// A scratch directory for local sockets, removed with everything in it when
/// dropped.
pub(super) struct LocalDir(std::path::PathBuf);

impl LocalDir {
    pub(super) fn new(label: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("dream-{label}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create local socket directory");
        Self(dir)
    }

    /// `name` inside the directory, as `sun_path` bytes.
    pub(super) fn path(&self, name: &str) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        self.0.join(name).as_os_str().as_bytes().to_vec()
    }

    /// A path inside the directory exactly as long as `sun_path` (108 bytes),
    /// which leaves no room for a terminating NUL. The OTP drivers refuse to
    /// bind one, but a C program may.
    pub(super) fn full_path(&self, fill: u8) -> Vec<u8> {
        let mut path = self.path("");
        assert!(
            path.len() < 100,
            "a scratch directory short enough: {path:?}"
        );
        path.resize(108, fill);
        path
    }
}

impl Drop for LocalDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Unix-domain socket of `kind` bound to `path`. rustix binds a path that
/// fills `sun_path` without a NUL, as `bind(2)` with a full `sockaddr_un` does.
pub(super) fn bound_local(kind: SocketType, path: &[u8]) -> OwnedFd {
    let fd = socket(AddressFamily::UNIX, kind).expect("local socket");
    let addr = rustix::net::SocketAddrUnix::new(path).expect("a path rustix can bind");
    rustix::net::bind(&fd, &addr).expect("bind local socket");
    fd
}

/// The rendering of `bytes` as an Erlang binary.
pub(super) fn binary(bytes: &[u8]) -> String {
    let items: Vec<String> = bytes.iter().map(u8::to_string).collect();
    format!("<<{}>>", items.join(","))
}
