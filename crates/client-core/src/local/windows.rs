//! Finds out who is at the other end of a connection on this computer.
#![expect(unsafe_code, reason = "no library offers these calls in a safe form")]

use std::{io, net::SocketAddr, slice};

use windows::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, WIN32_ERROR},
    NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_CONNECTIONS},
    Networking::WinSock::AF_INET,
    Security::{GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};
use windows::core::Owned;

pub fn is_same_user(peer: SocketAddr, here: SocketAddr) -> io::Result<bool> {
    let Some(process) = owner(&connections()?, peer, here) else {
        return Ok(false);
    };
    // SAFETY: takes no pointers, and the handle is closed at the end.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process) };
    // Windows does not let everyone look at the programs of others.
    let Ok(process) = process else {
        return Ok(false);
    };
    // SAFETY: nothing else owns this handle.
    let process = unsafe { Owned::new(process) };
    // SAFETY: takes nothing. This handle needs no closing.
    let us = unsafe { GetCurrentProcess() };
    Ok(user(*process).is_ok_and(|them| user(us).is_ok_and(|us| us == them)))
}

/// All TCP connections, in the form of `MIB_TCPTABLE_OWNER_PID`: a count, and six
/// numbers for each.
fn connections() -> io::Result<Vec<u32>> {
    let mut table: Vec<u32> = Vec::new();
    loop {
        let mut size = u32::try_from(size_of_val(table.as_slice())).map_err(io::Error::other)?;
        // SAFETY: the table has room for `size` bytes.
        let status = WIN32_ERROR(unsafe {
            GetExtendedTcpTable(
                Some(table.as_mut_ptr().cast()),
                &mut size,
                false,
                AF_INET.0.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        });
        if status != ERROR_INSUFFICIENT_BUFFER {
            status.ok()?;
            return Ok(table);
        }
        // Some more, because connections can be added at any time.
        table.resize(size as usize / size_of::<u32>() + 60, 0);
    }
}

/// Finds the process that has the end `peer` of the connection to `here`.
fn owner(table: &[u32], peer: SocketAddr, here: SocketAddr) -> Option<u32> {
    // Windows keeps addresses and ports in the order of the network.
    let show = |address: SocketAddr| match address {
        SocketAddr::V4(v4) => {
            let port = u16::from_ne_bytes(v4.port().to_be_bytes());
            Some([u32::from_ne_bytes(v4.ip().octets()), port.into()])
        }
        SocketAddr::V6(_) => None,
    };
    let ends = [show(peer)?, show(here)?].concat();
    let (count, rows) = table.split_first()?;
    let mut rows = rows.as_chunks::<6>().0.iter().take(*count as usize);
    rows.find(|row| row[1..5] == ends[..]).map(|row| row[5])
}

/// The security identifier of the account that a process runs as.
fn user(process: HANDLE) -> io::Result<Vec<u8>> {
    let mut token = HANDLE::default();
    // SAFETY: the pointer is valid for the call.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }?;
    // SAFETY: nothing else owns this handle.
    let token = unsafe { Owned::new(token) };
    // Large enough for every identifier, and aligned for the pointer in it.
    let mut buffer = [0_u64; 32];
    let mut used = 0;
    // SAFETY: the buffer has room for the given number of bytes.
    unsafe {
        GetTokenInformation(
            *token,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            &mut used,
        )
    }?;
    // SAFETY: the call succeeded, so the buffer starts with this, and its
    // identifier is in the same buffer.
    unsafe {
        let sid = (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        Ok(slice::from_raw_parts(sid.0.cast(), GetLengthSid(sid) as usize).to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_owner_of_the_right_connection() {
        let ip = u32::from_ne_bytes([127, 0, 0, 1]);
        let port = |port: u16| u32::from(port.to_be());
        let (one, two) = (port(8080), port(50000));
        // The last one is beyond the count.
        let table = [
            &[2_u32][..],
            &[5, ip, one, ip, two, 10],
            &[5, ip, two, ip, one, 11],
            &[5, ip, port(9), ip, one, 12],
        ]
        .concat();
        let here = "127.0.0.1:8080".parse().unwrap();
        let find = |peer: &str| owner(&table, peer.parse().unwrap(), here);
        assert_eq!(find("127.0.0.1:50000"), Some(11));
        assert_eq!(find("127.0.0.1:9"), None);
        assert_eq!(find("127.0.0.2:50000"), None);
    }
}
