//! Shared TLS registry and owner-exit terminal for the selected composition.
//!
//! Public `ssl:*` calls execute pinned OTP `ssl.beam` bodies. The retained
//! registry remains unpopulated until a complete selected native TLS socket
//! producer is proven necessary by a real BEAM differential.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, RwLock as StdRwLock};

use dreamvm_resources::{Resource, socket_delivery};

use crate::resource::{
    TlsListenerCell, TlsListenerState, TlsSocketInner, TlsSocketState, tls_listener_close,
    tls_socket_close,
};

include!("tls_registry.rs");
include!("tls_owner_exit.rs");
