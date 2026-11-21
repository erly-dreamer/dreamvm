//! Drives a descriptor without a VM: a host whose port table and process
//! directory are never asked to deliver, a [`Ctx`] for one call, and a reader
//! that prints the messages the call queued as Erlang terms.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use dreamvm_core_actor::PidSlotDirectory;
use dreamvm_core_actor::io_port_driver::{DirectoryIoTrapHost, PortTable};
use dreamvm_core_actor::kernel::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_word::{AtomTable, RawWord, TAG_BOXED, TAG_CONS, TAG_TUPLE};
use rustix::net::{AddressFamily, SocketFlags, SocketType};

use super::{Ctx, Desc, InetHost, InetProto, STATE_CONNECTED, addr::Family};
use crate::core_port_host::CorePortAtoms;

/// The port every message names; it prints as `Port`.
pub(super) const PORT: RawWord = RawWord::port(7, 0);
/// The process making each call; it prints as `Caller`.
pub(super) const CALLER: RawWord = RawWord::pid(9, 0);

pub(super) struct Harness {
    pub(super) host: Arc<InetHost>,
}

impl Harness {
    pub(super) fn new() -> Self {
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
        let host = InetHost::new(table, trap, atoms, Arc::new(move || Arc::clone(&code)));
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
            exit: None,
            unbusy: false,
            finish_close: false,
        }
    }

    /// The messages `cx` queued since the last call, as `To ! Message` lines;
    /// `To` is `owner` for the port's connected process.
    pub(super) fn take_messages(&self, cx: &mut Ctx<'_>) -> Vec<String> {
        std::mem::take(&mut cx.sends)
            .into_iter()
            .map(|(to, msg)| {
                let to = to.map_or_else(|| "owner".to_owned(), |pid| self.word(pid, &[]));
                format!("{to} ! {}", self.render(&msg))
            })
            .collect()
    }

    fn render(&self, msg: &DetachedTerm) -> String {
        match msg {
            DetachedTerm::Immediate(word) => self.word(*word, &[]),
            DetachedTerm::Slab(slab) => self.word(slab.root, &slab.words),
            DetachedTerm::InlineWords { root, len, words } => {
                self.word(*root, &words[..usize::from(*len)])
            }
        }
    }

    fn word(&self, word: RawWord, words: &[RawWord]) -> String {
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
                    .map(|w| self.word(*w, words))
                    .collect();
                format!("{{{}}}", items.join(","))
            }
            TAG_CONS => {
                let mut items = Vec::new();
                let mut cell = word;
                while cell.tag() == TAG_CONS {
                    items.push(self.word(words[cell.ptr_index()], words));
                    cell = words[cell.ptr_index() + 1];
                }
                let tail = if cell == RawWord::NIL {
                    String::new()
                } else {
                    format!("|{}", self.word(cell, words))
                };
                format!("[{}{tail}]", items.join(","))
            }
            TAG_BOXED => {
                let len = RawWord::header_payload(words[at].0);
                assert_eq!(words[at], RawWord::heap_bin_header(len), "a heap binary");
                let bytes: Vec<String> = (0..len)
                    .map(|i| ((words[at + 1 + i / 8].0 >> (8 * (i % 8))) & 0xff).to_string())
                    .collect();
                format!("<<{}>>", bytes.join(","))
            }
            _ => format!("{word:?}"),
        }
    }
}

/// A connected TCP descriptor over one end of a nonblocking stream socket
/// pair, and the other end.
pub(super) fn connected() -> (Desc, OwnedFd) {
    let (ours, peer) = rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .expect("socketpair");
    let mut desc = Desc::new(InetProto::Tcp);
    desc.socket = Some(Arc::new(ours));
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
