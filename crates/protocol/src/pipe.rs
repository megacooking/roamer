//! Carries messages of [`lanes`](crate::lanes) through the pipes of a program without a
//! runtime. Two threads move them.

use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    pin::{Pin, pin},
    sync::mpsc,
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{
    lanes::{self, Message, read_message, write_message},
    stream,
};

pub struct Pipe {
    messages: mpsc::Receiver<(Message, Instant)>,
    /// What came while somebody waited for something else.
    early: VecDeque<(Message, Instant)>,
    /// Answers about the clipboard that nobody waits for any more.
    late: usize,
    pub out: Out,
}

/// The way to the other side. What is sent after the end is lost.
#[derive(Clone)]
pub struct Out(mpsc::Sender<Message>);

/// The other side has left.
#[derive(Debug, PartialEq, Eq)]
pub struct Gone;

impl Out {
    pub fn new(to_other: mpsc::Sender<Message>) -> Self {
        Self(to_other)
    }

    pub fn send(&self, lane: u32, message: Vec<u8>) {
        let _ = self.0.send((lane, message));
    }

    /// For [`ToHost`](stream::ToHost) and [`ToClient`](stream::ToClient).
    pub fn tell(&self, message: &impl Serialize) {
        let text = serde_json::to_vec(message).expect("it is plain data");
        self.send(stream::CONTROL, text);
    }

    /// Answers the wish of the other side to paste.
    pub fn clipboard(&self, data: Option<Vec<u8>>) {
        // The first byte comes on top.
        let data = data.filter(|data| data.len() < lanes::LARGEST_FROM_CLIENT - 64);
        let mut message = vec![u8::from(data.is_some())];
        message.extend(data.unwrap_or_default());
        self.send(stream::CLIPBOARD, message);
    }
}

impl Pipe {
    /// `wake` is called when there is a message, and when there will be none.
    pub fn on(from: File, to: File, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (to_us, messages) = mpsc::channel();
        let (to_other, replies) = mpsc::channel();
        let named = |name: &str| thread::Builder::new().name(name.to_owned());
        named("reads").spawn(move || {
            // It ends when the other side leaves. Why makes no difference.
            let _ = read(from, &to_us, &wake);
            drop(to_us);
            wake();
        })?;
        // If it fails, the other side has gone, and then there is nothing to read either.
        named("writes").spawn(move || write(to, &replies))?;
        Ok(Self {
            messages,
            early: VecDeque::new(),
            late: 0,
            out: Out::new(to_other),
        })
    }

    /// The next message, and when it came. Nothing if there is none yet.
    pub fn message(&mut self) -> Result<Option<(Message, Instant)>, Gone> {
        loop {
            let next = match self.early.pop_front() {
                Some(early) => early,
                None => match self.messages.try_recv() {
                    Ok(next) => next,
                    Err(mpsc::TryRecvError::Empty) => return Ok(None),
                    Err(mpsc::TryRecvError::Disconnected) => return Err(Gone),
                },
            };
            if !self.is_late(&next.0) {
                return Ok(Some(next));
            }
        }
    }

    fn is_late(&mut self, message: &Message) -> bool {
        let is_late = self.late > 0 && message.0 == stream::CLIPBOARD;
        self.late -= usize::from(is_late);
        is_late
    }

    /// Waits for the answer to a wish to paste. The other messages come later.
    pub fn pasted(&mut self, at_most: Duration) -> Option<Vec<u8>> {
        let until = Instant::now() + at_most;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(left) {
                Ok((message, _)) if self.is_late(&message) => {}
                Ok(((stream::CLIPBOARD, mut answer), _)) => {
                    let is_there = answer.first() == Some(&1);
                    return is_there.then(|| answer.split_off(1));
                }
                Ok(other) => self.early.push_back(other),
                Err(error) => {
                    self.late += usize::from(error == mpsc::RecvTimeoutError::Timeout);
                    return None;
                }
            }
        }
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
    use super::*;
    use crate::stream::{Content, ToHost};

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
    fn messages_go_both_ways_until_the_other_side_leaves() {
        let (from, theirs) = pipe();
        let (answers, to) = pipe();
        let (woken, wakes) = mpsc::channel();
        let wake = move || {
            let _ = woken.send(());
        };
        let mut ours = Pipe::on(from, to, wake).unwrap();
        assert!(ours.message().unwrap().is_none());
        let mut theirs = Blocking(theirs);
        let mut send = |lane, message: &[u8]| {
            at_once(write_message(&mut theirs, lane, message)).unwrap();
            wakes.recv_timeout(SOON).unwrap();
        };
        // More than fits into the pipe.
        let long = vec![7; 1 << 20];
        send(9, &long);
        assert_eq!(ours.message().unwrap().unwrap().0, (9, long));

        ours.out.clipboard(Some(b"copied".to_vec()));
        ours.out.tell(&ToHost::Paste(Content::Text));
        let mut answers = Blocking(answers);
        let mut next = || at_once(read_message(&mut answers)).unwrap().unwrap();
        let (first, second) = (next(), next());
        assert_eq!(first, (stream::CLIPBOARD, b"\x01copied".to_vec()));
        assert_eq!(second, (stream::CONTROL, br#"{"paste":"text"}"#.to_vec()));

        // The answer is late, and must not become the answer to the next wish.
        assert_eq!(ours.pasted(Duration::ZERO), None);
        send(stream::CLIPBOARD, b"\x01late");
        send(8, b"something else");
        send(stream::CLIPBOARD, b"\x01in time");
        assert_eq!(ours.pasted(SOON).as_deref(), Some(&b"in time"[..]));
        assert_eq!(ours.message().unwrap().unwrap().0.0, 8);

        drop(theirs);
        wakes.recv_timeout(SOON).unwrap();
        while ours.message() != Err(Gone) {
            thread::yield_now();
        }
    }
}
