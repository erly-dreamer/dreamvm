//! Tests for `NetKernelHost` (v0.1 stub surface).
//!
//! At v0.1 `rizer-node-tokio` is Mode A only; the active `NetKernelHost`
//! surface is deferred until Mode B/C. These tests verify the stub surface
//! compiles and that the type is constructable with the expected signature.
//!
//! Coverage:
//! - `NetKernelHost::new` accepts a `&Node` reference.
//! - The type is `Send` (required for tokio task use).

use rizer_node_tokio::{Node, NodeConfig};

use rizer_net_kernel_host_tokio::NetKernelHost;

fn test_node() -> Node {
    let config = NodeConfig {
        creation: 1,
        ..NodeConfig::default()
    };
    Node::new(config).expect("node start")
}

#[tokio::test]
async fn construct_host_from_node() {
    let node = test_node();
    let _host = NetKernelHost::new(&node);
}

fn assert_send<T: Send>() {}

#[test]
fn net_kernel_host_is_send() {
    assert_send::<NetKernelHost>();
}
