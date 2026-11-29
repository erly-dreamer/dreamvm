//! An existing Rustler NIF crate, unchanged for DREAM.
//!
//! This is ordinary Rustler 0.37 code: on stock Erlang/OTP it builds as a
//! shared library that `:erlang.load_nif/2` opens. Under DREAM the same source
//! is compiled against DREAM's Rustler-compatible crate and linked into the
//! VM, so the Elixir wrapper module and this file stay as they are.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use rustler::{Resource, ResourceArc};

/// Lowercases header names and trims values, returning an Elixir map. HTTP
/// header names are case-insensitive, so `Webhook-Signature` and
/// `webhook-signature` become the same key.
///
/// Like a lot of older NIF code, this trusts its input: a `content-length`
/// that is not a number makes `unwrap` panic. Rustler turns the panic into the
/// Elixir error `:nif_panicked`, and the VM keeps running.
#[rustler::nif]
fn normalize_headers(headers: Vec<(String, String)>) -> HashMap<String, String> {
    headers
        .into_iter()
        .map(|(name, value)| {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_owned();
            if name == "content-length" {
                value.parse::<u64>().unwrap();
            }
            (name, value)
        })
        .collect()
}

/// The most recent payload fingerprints seen from one sender, used to drop
/// duplicate deliveries. Elixir holds it as an opaque reference; the Rust value
/// is freed when the last Elixir reference is garbage collected.
pub struct RollingWindow {
    capacity: usize,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    order: VecDeque<String>,
    members: HashSet<String>,
}

#[rustler::resource_impl]
impl Resource for RollingWindow {}

/// Creates a window that remembers the last `capacity` fingerprints.
#[rustler::nif]
fn window_new(capacity: usize) -> ResourceArc<RollingWindow> {
    ResourceArc::new(RollingWindow {
        capacity,
        seen: Mutex::new(Seen::default()),
    })
}

/// Records `fingerprint`. Returns `true` the first time it is seen and `false`
/// for a duplicate still inside the window. A window of capacity zero
/// remembers nothing, so every fingerprint is new.
#[rustler::nif]
fn window_record(window: ResourceArc<RollingWindow>, fingerprint: String) -> bool {
    if window.capacity == 0 {
        return true;
    }
    let mut seen = window.seen.lock().unwrap();
    if seen.members.contains(&fingerprint) {
        return false;
    }
    if seen.order.len() == window.capacity
        && let Some(oldest) = seen.order.pop_front()
    {
        seen.members.remove(&oldest);
    }
    seen.order.push_back(fingerprint.clone());
    seen.members.insert(fingerprint);
    true
}

/// How many fingerprints the window currently holds.
#[rustler::nif]
fn window_size(window: ResourceArc<RollingWindow>) -> usize {
    window.seen.lock().unwrap().order.len()
}

rustler::init!("Elixir.WebhookHmac.LegacyNif");
