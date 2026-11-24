//! Consolidated fast test suite for `erly-dist`.

mod connection_unit;
mod erldist_oracle;
mod erldist_proptest;
mod frag_oracle;
mod handshake_unit;
mod inet_opts_round_trip;
mod prepared_send;
mod rpc_oracle;
mod rpc_proptest;
mod rpc_unit;

#[cfg(feature = "blocking")]
mod blocking_unit;
#[cfg(feature = "blocking")]
mod blocking_waker;
#[cfg(feature = "blocking")]
mod rpc_blocking_drive;
#[cfg(feature = "blocking")]
mod rpc_blocking_unit;

#[cfg(all(feature = "blocking", feature = "tls"))]
mod tls_blocking_adapter_swap;
#[cfg(all(feature = "blocking", feature = "tls"))]
#[allow(dead_code)]
mod tls_blocking_gen_certs;
#[cfg(all(feature = "blocking", feature = "tls"))]
mod tls_blocking_unit;
#[cfg(all(feature = "blocking", feature = "tls"))]
mod tls_blocking_waker;

#[cfg(feature = "tokio")]
mod rpc_tokio_driver;
#[cfg(feature = "tokio")]
mod rpc_tokio_erpc;
#[cfg(feature = "tokio")]
mod tokio_in_memory;
#[cfg(feature = "tokio")]
mod tokio_unit;

#[cfg(all(feature = "tokio", feature = "tls"))]
#[allow(dead_code)]
mod tls_tokio_gen_certs;
#[cfg(all(feature = "tokio", feature = "tls"))]
mod tls_tokio_unit;

#[cfg(feature = "quic")]
mod quic_transport;

#[cfg(all(feature = "pool", feature = "blocking"))]
mod pool_blocking_lifecycle;
#[cfg(all(feature = "pool", feature = "tokio"))]
mod pool_tokio;
