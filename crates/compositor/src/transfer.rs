//! Moves data through the pipes of apps, which may be slow or stuck.

use std::{
    io,
    os::fd::OwnedFd,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::Errno,
};

/// How long an app may do nothing.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long it may take altogether.
const DEADLINE: Duration = Duration::from_secs(60);
const MAX_SIZE: usize = 128 << 20;

pub fn read(fd: &OwnedFd) -> io::Result<Vec<u8>> {
    let end = Instant::now() + DEADLINE;
    let mut data = Vec::new();
    let mut part = vec![0; 1 << 16];
    unblock(fd)?;
    loop {
        match rustix::io::read(fd, &mut part) {
            Ok(0) => return Ok(data),
            Ok(count) if data.len() + count > MAX_SIZE => {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            Ok(count) => data.extend_from_slice(&part[..count]),
            Err(Errno::AGAIN) => wait(fd, PollFlags::IN, end)?,
            Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

pub fn write(fd: &OwnedFd, mut data: &[u8]) -> io::Result<()> {
    let end = Instant::now() + DEADLINE;
    unblock(fd)?;
    while !data.is_empty() {
        match rustix::io::write(fd, data) {
            Ok(count) => data = &data[count..],
            Err(Errno::AGAIN) => wait(fd, PollFlags::OUT, end)?,
            Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn unblock(fd: &OwnedFd) -> io::Result<()> {
    let flags = fcntl_getfl(fd)?;
    Ok(fcntl_setfl(fd, flags | OFlags::NONBLOCK)?)
}

fn wait(fd: &OwnedFd, event: PollFlags, end: Instant) -> io::Result<()> {
    let left = end.saturating_duration_since(Instant::now()).min(TIMEOUT);
    let timeout = Timespec::try_from(left).map_err(io::Error::other)?;
    match poll(&mut [PollFd::new(fd, event)], Some(&timeout)) {
        Ok(0) => Err(io::ErrorKind::TimedOut.into()),
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use rustix::pipe::{PipeFlags, pipe_with};

    use super::*;

    #[test]
    fn more_than_a_pipe_holds_gets_through() {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        let data: Vec<u8> = (0..1_000_000_u32).map(|at| at.to_le_bytes()[0]).collect();
        let copy = data.clone();
        let thread = std::thread::spawn(move || write(&writer, &copy));
        assert!(read(&reader).unwrap() == data);
        thread.join().unwrap().unwrap();
    }

    #[test]
    fn nobody_reads() {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        drop(reader);
        let error = write(&writer, b"text").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    }
}
