use std::net::SocketAddr;

use ffsp_protocol::medium::{LaneChannel, LaneProfile, framed_channel};
use ffsp_protocol::wire::LaneId;
use tokio::net::{TcpListener, TcpStream};

use crate::error::Result;

/// The port the rig listens on when nothing else is asked for.
pub const DEFAULT_PORT: u16 = 7423;
/// The IP-over-USB listener sits one port above the Wi-Fi one unless told otherwise.
pub const USB_NET_PORT_OFFSET: u16 = 1;

/// Accepts TCP lanes: Wi-Fi, or IP over USB when built with `bind_with`.
#[derive(Debug)]
pub struct TcpMedium {
    listener: TcpListener,
    profile: LaneProfile,
}

impl TcpMedium {
    pub async fn bind(address: SocketAddr) -> Result<Self> {
        Self::bind_with(address, LaneProfile::WIFI_INFRA).await
    }

    /// Binds a listener whose lanes carry `profile`. The engine schedules and groups lanes by
    /// the channel's profile, so an iPhone USB tether must be `USB_ACCESSORY`: with the Wi-Fi
    /// profile it would count as the same radio as Wi-Fi and the two would never stripe.
    pub async fn bind_with(address: SocketAddr, profile: LaneProfile) -> Result<Self> {
        Ok(Self {
            listener: TcpListener::bind(address).await?,
            profile,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    /// Waits for a peer to connect, and turns the socket into a lane.
    pub async fn accept(&self) -> Result<(LaneChannel, SocketAddr)> {
        let (stream, peer) = self.listener.accept().await?;
        Ok((lane_from(stream, self.profile)?, peer))
    }

    /// Reaches out to a peer instead of waiting for one.
    pub async fn connect(address: SocketAddr) -> Result<LaneChannel> {
        lane_from(TcpStream::connect(address).await?, LaneProfile::WIFI_INFRA)
    }
}

fn lane_from(stream: TcpStream, profile: LaneProfile) -> Result<LaneChannel> {
    // Chunks are a megabyte; waiting 40 ms for Nagle to fill a segment adds latency to every
    // frame and buys nothing, because the frames are already large.
    stream.set_nodelay(true)?;
    Ok(framed_channel(LaneId::HANDSHAKE, profile, stream))
}
