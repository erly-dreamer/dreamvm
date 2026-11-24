//! Async port-info client and typed RPC methods.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::port_info::{
    Item, PortInfo, PortInfoItem, encode_port_info_call_all, encode_port_info_call_item,
    encode_ports_call, parse_port_info_item_reply, parse_port_info_reply, parse_ports_reply,
};
use erly_symbols::{NodeName, Port};

use crate::port_info::tokio::PortInfoTokioClientError;

/// An async connection to a BEAM node for typed port inspection.
///
/// Production callers use [`Self::connect`]. [`Self::with_adapter`]
/// accepts custom authenticated transports and test adapters.
pub struct PortInfoTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, PortInfoTokioClientError>,
    PeerInfo,
);

impl PortInfoTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and start the async RPC driver.
    ///
    /// A zero local creation is rejected before EPMD lookup or network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, PortInfoTokioClientError> {
        let caller =
            LocalCaller::try_from(local).map_err(PortInfoTokioClientError::ZeroCreation)?;
        let connection = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(PortInfoTokioClientError::Connect)?;
        let peer_info = connection.peer().clone();
        Ok(Self(
            AsyncClient::spawn(connection, Rpc::new(caller, false)),
            peer_info,
        ))
    }
}

impl<A: AsyncAdapter + Send + 'static> PortInfoTokioClient<A> {
    /// Construct a client from an authenticated adapter and RPC state.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// Return the deadline applied to each RPC round trip.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the deadline applied to subsequent RPC round trips.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// Return the authenticated peer identity.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Shut down the background driver and report whether it exited cleanly.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    /// List all live port identifiers with `erlang:ports/0`.
    pub async fn ports(&self) -> Result<Vec<Port>, PortInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_ports_call()).await?;
        parse_ports_reply(reply, "erlang:ports").map_err(Into::into)
    }

    /// Read the full `erlang:port_info/1` property list.
    ///
    /// Returns [`PortInfoTokioClientError::PortDead`] when OTP returns
    /// `undefined`.
    pub async fn info(&self, port: Port) -> Result<PortInfo, PortInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_port_info_call_all(&port)).await?;
        parse_port_info_reply(reply, "erlang:port_info/1")?
            .ok_or(PortInfoTokioClientError::PortDead { port })
    }

    /// Read one typed `erlang:port_info/2` item.
    ///
    /// Returns `Ok(None)` if the port is dead. A live port without a
    /// registered name returns `Some(PortInfoItem::RegisteredName(None))`.
    pub async fn info_item(
        &self,
        port: Port,
        item: Item,
    ) -> Result<Option<PortInfoItem>, PortInfoTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_port_info_call_item(port, &item))
            .await?;
        parse_port_info_item_reply(reply, &item, "erlang:port_info/2").map_err(Into::into)
    }
}
