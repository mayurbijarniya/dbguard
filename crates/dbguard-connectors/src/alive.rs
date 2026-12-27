//! Notices a connection that died in silence, as when a laptop slept or moved
//! to another network. Without this, an answer could be awaited for hours.

use std::{io, time::Duration};

use socket2::{SockRef, TcpKeepalive};
use tokio::net::TcpStream;

pub const IDLE: Duration = Duration::from_secs(30);
pub const INTERVAL: Duration = Duration::from_secs(10);
pub const RETRIES: u32 = 4;

/// Asks the other side for a sign of life when it has been quiet.
pub fn watch(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let ask = TcpKeepalive::new()
        .with_time(IDLE)
        .with_interval(INTERVAL)
        .with_retries(RETRIES);
    SockRef::from(stream).set_tcp_keepalive(&ask)
}
