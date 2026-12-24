//! The messages from and to the host. A thread of its own moves them.

use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::mpsc,
    thread,
    time::Instant,
};

use anyhow::Context;
use roamer_protocol::{
    lanes::{self, Message, read_message, write_message},
    stream::{self, ToHost},
};
use rustix::{
    event::{EventfdFlags, eventfd},
    io::Errno,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::debug;

pub struct Host {
    /// The messages, and when they came. It ends with the connection.
    pub messages: mpsc::Receiver<(Message, Instant)>,
    /// Can be read when there is a message, or when there will be none.
    pub woken: OwnedFd,
    pub replies: Replies,
}

/// The way to the host. What is sent after the end is lost.
#[derive(Clone)]
pub struct Replies(UnboundedSender<Message>);

impl Replies {
    pub fn new(to_host: UnboundedSender<Message>) -> Self {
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
    pub fn on(pipe: OwnedFd) -> anyhow::Result<Self> {
        let pipe = UnixStream::from(pipe);
        pipe.set_nonblocking(true)?;
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        let woken = eventfd(0, flags).context("make an event")?;
        let wake = woken.try_clone()?;
        let (to_us, messages) = mpsc::channel();
        let (to_host, replies) = unbounded_channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()?;
        thread::Builder::new()
            .name("host".to_owned())
            .spawn(move || {
                let ended = runtime.block_on(carry(pipe, replies, &to_us, &wake));
                debug!(?ended, "the connection has ended");
                drop(to_us);
                let _ = notify(&wake);
            })?;
        Ok(Self {
            messages,
            woken,
            replies: Replies::new(to_host),
        })
    }

    /// Waits again for the next message.
    pub fn rest(&self) {
        let _ = rustix::io::read(&self.woken, &mut [0; 8]);
    }
}

fn notify(event: &OwnedFd) -> Result<(), Errno> {
    match rustix::io::write(event, &1_u64.to_ne_bytes()) {
        // It has been told more than often enough.
        Ok(_) | Err(Errno::AGAIN) => Ok(()),
        Err(error) => Err(error),
    }
}

async fn carry(
    pipe: UnixStream,
    mut replies: UnboundedReceiver<Message>,
    to_us: &mpsc::Sender<(Message, Instant)>,
    wake: &OwnedFd,
) -> io::Result<()> {
    let (mut from_host, mut to_host) = tokio::net::UnixStream::from_std(pipe)?.into_split();
    let read = async {
        while let Some(message) = read_message(&mut from_host).await? {
            if to_us.send((message, Instant::now())).is_err() {
                break;
            }
            notify(wake)?;
        }
        Ok(())
    };
    let write = async {
        while let Some((lane, message)) = replies.recv().await {
            write_message(&mut to_host, lane, &message).await?;
        }
        Ok(())
    };
    tokio::select! { ended = read => ended, ended = write => ended }
}
