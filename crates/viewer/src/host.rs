//! The messages from and to the host. Two threads move them between the pipes and the
//! desktop.

use std::{
    fs::File,
    io::{self, Read, Write},
    pin::{Pin, pin},
    sync::mpsc,
    task::{Context, Poll, Waker},
    thread,
    time::Instant,
};

use roamer_protocol::{
    lanes::{self, Message, read_message, write_message},
    stream::{self, ToHost},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tracing::debug;

pub struct Host {
    /// The messages, and when they came. It ends with the connection.
    pub messages: mpsc::Receiver<(Message, Instant)>,
    pub replies: Replies,
}

/// The way to the host. What is sent after the end is lost.
#[derive(Clone)]
pub struct Replies(mpsc::Sender<Message>);

impl Replies {
    pub fn new(to_host: mpsc::Sender<Message>) -> Self {
        Self(to_host)
    }

    pub fn tell(&self, message: &ToHost) {
        let text = serde_json::to_vec(message).expect("it is plain data");
        let _ = self.0.send((stream::CONTROL, text));
    }

    /// Answers the wish of an app on the host to paste.
    pub fn clipboard(&self, data: Option<Vec<u8>>) {
        // The first byte comes on top.
        let data = data.filter(|data| data.len() < lanes::LARGEST_FROM_CLIENT - 64);
        let mut message = vec![u8::from(data.is_some())];
        message.extend(data.unwrap_or_default());
        let _ = self.0.send((stream::CLIPBOARD, message));
    }
}

impl Host {
    /// `wake` is called when there is a message, and when there will be none.
    pub fn on(from: File, to: File, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (to_us, messages) = mpsc::channel();
        let (to_host, replies) = mpsc::channel();
        let named = |name: &str| thread::Builder::new().name(name.to_owned());
        named("from host").spawn(move || {
            let ended = read(from, &to_us, &wake);
            debug!(?ended, "the connection has ended");
            drop(to_us);
            wake();
        })?;
        // If it fails, the other side has gone, and then there is nothing to read either.
        named("to host").spawn(move || write(to, &replies))?;
        Ok(Self {
            messages,
            replies: Replies::new(to_host),
        })
    }
}

fn read(from: File, to_us: &mpsc::Sender<(Message, Instant)>, wake: &impl Fn()) -> io::Result<()> {
    let mut from = Blocking(from);
    while let Some(message) = at_once(read_message(&mut from))? {
        if to_us.send((message, Instant::now())).is_err() {
            break;
        }
        wake();
    }
    Ok(())
}

fn write(to: File, replies: &mpsc::Receiver<Message>) -> io::Result<()> {
    let mut to = Blocking(to);
    for (lane, message) in replies {
        at_once(write_message(&mut to, lane, &message))?;
    }
    Ok(())
}

/// A pipe that makes its thread wait, so that nothing here needs a runtime.
struct Blocking(File);

fn at_once<T>(work: impl Future<Output = T>) -> T {
    match pin!(work).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(done) => done,
        Poll::Pending => unreachable!("a blocking pipe is always ready"),
    }
}

impl AsyncRead for Blocking {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let count = self.get_mut().0.read(buffer.initialize_unfilled());
        Poll::Ready(count.map(|count| buffer.advance(count)))
    }
}

impl AsyncWrite for Blocking {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.get_mut().0.write(data))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const SOON: Duration = Duration::from_secs(5);

    /// Both ends of a pipe.
    fn pipe() -> (File, File) {
        let (reader, writer) = io::pipe().unwrap();
        #[cfg(unix)]
        return (
            std::os::fd::OwnedFd::from(reader).into(),
            std::os::fd::OwnedFd::from(writer).into(),
        );
        #[cfg(windows)]
        return (
            std::os::windows::io::OwnedHandle::from(reader).into(),
            std::os::windows::io::OwnedHandle::from(writer).into(),
        );
    }

    #[test]
    fn messages_go_both_ways_until_the_host_leaves() {
        let (from, theirs) = pipe();
        let (answers, to) = pipe();
        let (woken, wakes) = mpsc::channel();
        let wake = move || {
            let _ = woken.send(());
        };
        let host = Host::on(from, to, wake).unwrap();
        let mut theirs = Blocking(theirs);
        // More than fits into the pipe.
        let long = vec![7; 1 << 20];
        at_once(write_message(&mut theirs, 9, &long)).unwrap();
        wakes.recv_timeout(SOON).unwrap();
        let (message, _) = host.messages.recv_timeout(SOON).unwrap();
        assert_eq!(message, (9, long));

        host.replies.clipboard(Some(b"copied".to_vec()));
        host.replies.tell(&ToHost::Close(3));
        let mut answers = Blocking(answers);
        let mut next = || at_once(read_message(&mut answers)).unwrap().unwrap();
        let (first, second) = (next(), next());
        assert_eq!(first, (stream::CLIPBOARD, b"\x01copied".to_vec()));
        assert_eq!(second, (stream::CONTROL, br#"{"close":3}"#.to_vec()));

        drop(theirs);
        wakes.recv_timeout(SOON).unwrap();
        assert!(host.messages.recv_timeout(SOON).is_err());
    }
}
