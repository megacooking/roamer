//! A port on this machine for a viewer that can only connect to an address.

use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};

use tokio::net::{TcpListener, TcpStream};
use tracing::warn;

/// A random port on 127.0.0.1 that takes one connection.
///
/// Everyone who is logged in on this machine can connect to such a port, and
/// the session behind it asks for no password. So the port closes after the
/// first connection, and on Linux that has to come from the same user.
#[derive(Debug)]
pub struct LocalPort(TcpListener);

impl LocalPort {
    pub async fn open() -> io::Result<Self> {
        Ok(Self(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?))
    }

    pub fn address(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }

    pub async fn accept(self) -> io::Result<TcpStream> {
        let here = self.address()?;
        loop {
            let (stream, peer) = self.0.accept().await?;
            if is_same_user(peer, here)? {
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            warn!("another user on this machine tried to connect to the session");
        }
    }
}

#[cfg(target_os = "linux")]
fn is_same_user(peer: SocketAddr, here: SocketAddr) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let us = std::fs::metadata("/proc/self")?.uid();
    let table = std::fs::read_to_string("/proc/net/tcp")?;
    Ok(owner(&table, peer, here) == Some(us))
}

// Finding the owner needs another API there. Closing after one connection still applies.
#[cfg(not(target_os = "linux"))]
fn is_same_user(_peer: SocketAddr, _here: SocketAddr) -> io::Result<bool> {
    Ok(true)
}

/// Finds who owns the socket that goes from `peer` to `here`.
#[cfg(target_os = "linux")]
fn owner(table: &str, peer: SocketAddr, here: SocketAddr) -> Option<u32> {
    // The kernel prints an address as it is in memory, and a port as a number.
    let show = |address: SocketAddr| match address {
        SocketAddr::V4(v4) => {
            let ip = u32::from_ne_bytes(v4.ip().octets());
            Some(format!("{ip:08X}:{:04X}", v4.port()))
        }
        SocketAddr::V6(_) => None,
    };
    let (peer, here) = (show(peer)?, show(here)?);
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let matches = *fields.get(1)? == peer && *fields.get(2)? == here;
        matches.then(|| fields.get(7)?.parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn takes_one_connection_from_this_user() {
        let port = LocalPort::open().await.unwrap();
        let address = port.address().unwrap();
        assert!(address.ip().is_loopback());
        let (accepted, connected) = tokio::join!(port.accept(), TcpStream::connect(address));
        connected.unwrap().write_all(b"hi").await.unwrap();
        let mut got = Vec::new();
        accepted.unwrap().read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"hi");
        assert!(TcpStream::connect(address).await.is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_the_owner_of_the_right_socket() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   \
             0: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 1\n   \
             1: 0100007F:C350 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1001        0 2\n";
        let (here, peer) = ("127.0.0.1:8080", "127.0.0.1:50000");
        let (here, peer) = (here.parse().unwrap(), peer.parse().unwrap());
        assert_eq!(owner(table, peer, here), Some(1001));
        assert_eq!(owner(table, "127.0.0.1:1".parse().unwrap(), here), None);
    }
}
