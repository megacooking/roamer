//! Carries the messages of a session with little delay, also if the network loses some.
//!
//! Every message belongs to a lane and has a QUIC stream of its own. The messages of a
//! lane arrive in order, and a lost packet holds up only its own lane. Repair data
//! follows in datagrams. With it the receiver works out what is missing and does not
//! wait until it is sent again. QUIC still sends it again if that is not enough.
//!
//! On both sides the messages go through a pipe to another program:
//!
//! ```text
//! length of the payload u32, lane u32, payload
//! ```
//!
//! A QUIC stream has the lane u32, the place in the lane u64, the length of all of it
//! u32, and the payload. A datagram has the number of the stream u64, the length of the
//! message u32, the number of the repair shard u16, and the shard. All numbers are
//! little-endian.

use std::{
    collections::{BTreeMap, HashMap, hash_map::Entry},
    io,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use quinn::{Connection, RecvStream, SendStream, VarInt};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
};

pub type Message = (u32, Vec<u8>);

/// Goes first when there is more to send than the network takes.
pub const FIRST_LANE: u32 = 0;
/// Goes only when there is nothing else to send, and without repair data.
pub const LAST_LANE: u32 = u32::MAX - 3;
/// The largest message that each side may send. Neither is ever that large, but a
/// broken or hostile side must not fill the memory of the other.
pub const LARGEST_FROM_HOST: usize = 256 << 20;
pub const LARGEST_FROM_CLIENT: usize = 64 << 20;
/// How many messages can be under way at once.
pub(crate) const STREAMS: u32 = 1024;

/// Fits into a datagram on every network that QUIC works on.
const SHARD: usize = 1024;
const HEADER: usize = 16;
const REPAIR_HEADER: usize = 14;
/// A larger message takes so long anyway that repair data would cost more time than it
/// saves.
const MOST_SHARDS: usize = 128;
/// Repair data in the same packet as the message would be lost with it.
const REPAIR_DELAY: Duration = Duration::from_millis(3);
/// How many bytes can wait for the network before the pipe has to wait, too.
const WAITING: u32 = 16 << 20;

/// How many shards a message has, and how many more repair them.
fn shards(length: usize) -> (usize, usize) {
    let count = length.div_ceil(SHARD);
    match count {
        1 => (1, 1),
        2..=MOST_SHARDS => (count, 2 + count / 5),
        _ => (count, 0),
    }
}

/// The last one is filled up with zeros.
fn shard(message: &[u8], number: usize) -> [u8; SHARD] {
    let mut shard = [0; SHARD];
    let start = number * SHARD;
    let part = &message[start..message.len().min(start + SHARD)];
    shard[..part.len()].copy_from_slice(part);
    shard
}

fn repair_shards(message: &[u8]) -> Vec<Vec<u8>> {
    match shards(message.len()) {
        (_, 0) => Vec::new(),
        // It does not need the zeros.
        (1, _) => vec![message.to_vec()],
        (count, more) => {
            let shards = (0..count).map(|number| shard(message, number));
            reed_solomon_simd::encode(count, more, shards).unwrap_or_default()
        }
    }
}

struct Sender {
    connection: Connection,
    next: HashMap<u32, u64>,
    room: Arc<Semaphore>,
    /// Dropping them stops them.
    sending: JoinSet<()>,
}

impl Sender {
    fn new(connection: Connection) -> Self {
        Self {
            connection,
            next: HashMap::new(),
            room: Arc::new(Semaphore::new(WAITING as usize)),
            sending: JoinSet::new(),
        }
    }

    /// Returns as soon as there is room for more.
    async fn send(&mut self, lane: u32, payload: &[u8]) {
        while self.sending.try_join_next().is_some() {}
        let next = self.next.entry(lane).or_default();
        let number = *next;
        *next += 1;
        let message = with_header(lane, number, payload);
        let size = u32::try_from(message.len()).unwrap_or(WAITING);
        let room = self.room.clone().acquire_many_owned(size.min(WAITING));
        let room = room.await;
        let connection = self.connection.clone();
        self.sending.spawn(async move {
            // It fails if the other side has repaired the message or has left.
            let _ = send(&connection, lane, &message).await;
            drop(room);
        });
    }
}

fn with_header(lane: u32, number: u64, payload: &[u8]) -> Vec<u8> {
    let length = HEADER + payload.len();
    let mut message = Vec::with_capacity(length);
    message.extend(lane.to_le_bytes());
    message.extend(number.to_le_bytes());
    message.extend(u32::try_from(length).unwrap_or(u32::MAX).to_le_bytes());
    message.extend(payload);
    message
}

async fn send(connection: &Connection, lane: u32, message: &[u8]) -> io::Result<()> {
    let mut stream = connection.open_uni().await?;
    let _ = stream.set_priority(match lane {
        FIRST_LANE => 1,
        LAST_LANE => -1,
        _ => 0,
    });
    let index = stream.id().index();
    stream.write_all(message).await?;
    let _ = stream.finish();
    if lane == LAST_LANE {
        return Ok(());
    }
    tokio::time::sleep(REPAIR_DELAY).await;
    for (number, shard) in repair_shards(message).into_iter().enumerate() {
        let mut datagram = Vec::with_capacity(REPAIR_HEADER + shard.len());
        datagram.extend(index.to_le_bytes());
        datagram.extend(&message[HEADER - 4..HEADER]);
        datagram.extend(u16::try_from(number).unwrap_or(u16::MAX).to_le_bytes());
        datagram.extend(shard);
        // Without repair data, QUIC sends again what is lost.
        let _ = connection.send_datagram(datagram.into());
    }
    Ok(())
}

/// A message of which some has arrived.
#[derive(Default)]
struct Arriving {
    bytes: Vec<u8>,
    /// Known once the header or a repair shard is there.
    length: Option<usize>,
    /// How much of all, and of each shard, is there.
    received: usize,
    filled: Vec<usize>,
    repair: BTreeMap<usize, Bytes>,
    /// Ends the stream, so that nothing of it is sent again.
    stop: Option<oneshot::Sender<()>>,
    done: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the other side has sent a message that is broken or too large")]
struct Broken;

impl Arriving {
    fn grow(&mut self, length: usize) {
        if self.bytes.len() < length {
            self.bytes.resize(length, 0);
            self.filled.resize(length.div_ceil(SHARD), 0);
        }
    }

    /// QUIC gives every byte only once.
    fn add(&mut self, offset: usize, part: &[u8], largest: usize) -> Result<(), Broken> {
        let end = offset.checked_add(part.len()).ok_or(Broken)?;
        if end > self.length.unwrap_or(largest) {
            return Err(Broken);
        }
        self.grow(end);
        self.bytes[offset..end].copy_from_slice(part);
        self.received += part.len();
        let mut at = offset;
        while at < end {
            let next = end.min((at / SHARD + 1) * SHARD);
            self.filled[at / SHARD] += next - at;
            at = next;
        }
        let first = SHARD.min(self.bytes.len());
        if self.length.is_none() && first >= HEADER && self.filled[0] == first {
            let length = [12, 13, 14, 15].map(|at| self.bytes[at]);
            self.learn(length, largest)?;
        }
        Ok(())
    }

    fn learn(&mut self, length: [u8; 4], largest: usize) -> Result<(), Broken> {
        let length = usize::try_from(u32::from_le_bytes(length)).map_err(|_| Broken)?;
        if !(HEADER..=largest).contains(&length) || self.bytes.len() > length {
            return Err(Broken);
        }
        self.length = Some(length);
        Ok(())
    }

    /// Returns the message once enough of it is there.
    fn finish(&mut self) -> Option<Vec<u8>> {
        let length = self.length?;
        if self.received < length && !self.repair(length) {
            return None;
        }
        self.done = true;
        self.repair.clear();
        self.filled = Vec::new();
        self.stop = None;
        Some(std::mem::take(&mut self.bytes))
    }

    fn repair(&mut self, length: usize) -> bool {
        let (count, more) = shards(length);
        if self.repair.is_empty() || more == 0 {
            return false;
        }
        self.grow(length);
        let size = |number: usize| SHARD.min(length - number * SHARD);
        let is_there = |number: &usize| self.filled[*number] == size(*number);
        if count - (0..count).filter(is_there).count() > self.repair.len() {
            return false;
        }
        if count == 1 {
            let copy = self.repair.values().find(|copy| copy.len() == length);
            return copy.map(|copy| self.bytes.copy_from_slice(copy)).is_some();
        }
        let there = (0..count).filter(is_there);
        let there = there.map(|number| (number, shard(&self.bytes, number)));
        let repair = self.repair.iter().map(|(number, shard)| (*number, shard));
        let Ok(repaired) = reed_solomon_simd::decode(count, more, there, repair) else {
            return false;
        };
        for (number, shard) in repaired {
            let start = number * SHARD;
            self.bytes[start..start + size(number)].copy_from_slice(&shard[..size(number)]);
        }
        true
    }

    fn size(&self) -> usize {
        let repair: usize = self.repair.values().map(Bytes::len).sum();
        self.bytes.len() + repair
    }
}

/// Puts the messages together again. It does not know the network.
struct Receiver {
    arriving: BTreeMap<u64, Arriving>,
    /// Everything before this stream is done and forgotten.
    begin: u64,
    /// The next message of each lane, and those that came too early.
    lanes: HashMap<u32, (u64, BTreeMap<u64, Vec<u8>>)>,
    largest: usize,
    /// The bytes that wait here.
    held: usize,
}

impl Receiver {
    fn new(largest: usize) -> Self {
        Self {
            arriving: BTreeMap::new(),
            begin: 0,
            lanes: HashMap::new(),
            largest,
            held: 0,
        }
    }

    fn opened(&mut self, stream: u64, stop: oneshot::Sender<()>) {
        // Dropping `stop` also ends the stream.
        if stream >= self.begin {
            let it = self.arriving.entry(stream).or_default();
            it.stop = (!it.done).then_some(stop);
        }
    }

    fn part(&mut self, stream: u64, offset: u64, part: &[u8]) -> Result<Vec<Message>, Broken> {
        let offset = usize::try_from(offset).map_err(|_| Broken)?;
        let largest = self.largest;
        self.change(stream, |it| it.add(offset, part, largest))
    }

    fn datagram(&mut self, mut datagram: Bytes) -> Result<Vec<Message>, Broken> {
        if datagram.len() < REPAIR_HEADER || datagram.len() > REPAIR_HEADER + SHARD {
            return Err(Broken);
        }
        let shard = datagram.split_off(REPAIR_HEADER);
        let stream = u64::from_le_bytes(datagram[..8].try_into().map_err(|_| Broken)?);
        let length: [u8; 4] = datagram[8..12].try_into().map_err(|_| Broken)?;
        let number = u16::from_le_bytes([datagram[12], datagram[13]]);
        // It is for a stream that cannot exist yet.
        if stream > self.begin + 4 * u64::from(STREAMS) {
            return Ok(Vec::new());
        }
        let largest = self.largest;
        self.change(stream, |it| {
            match it.length {
                None => it.learn(length, largest)?,
                Some(known) if known != u32::from_le_bytes(length) as usize => return Err(Broken),
                Some(_) => {}
            }
            let (count, more) = shards(it.length.unwrap_or_default());
            if usize::from(number) >= more || (count > 1 && shard.len() != SHARD) {
                return Err(Broken);
            }
            it.repair.insert(number.into(), shard);
            Ok(())
        })
    }

    fn change(
        &mut self,
        stream: u64,
        change: impl FnOnce(&mut Arriving) -> Result<(), Broken>,
    ) -> Result<Vec<Message>, Broken> {
        if stream < self.begin {
            return Ok(Vec::new());
        }
        let it = self.arriving.entry(stream).or_default();
        if it.done {
            return Ok(Vec::new());
        }
        let before = it.size();
        change(it)?;
        let finished = it.finish();
        self.held = self.held + it.size() - before;
        let mut messages = Vec::new();
        if let Some(message) = finished {
            self.forget_old();
            self.sort_in(message, &mut messages)?;
        }
        if self.held > 2 * self.largest {
            return Err(Broken);
        }
        Ok(messages)
    }

    /// Repair data can come after its message is done, so it stays known for a while.
    fn forget_old(&mut self) {
        while self.arriving.len() > 2 * STREAMS as usize {
            match self.arriving.first_entry() {
                Some(first) if first.get().done => {
                    self.begin = first.key() + 1;
                    first.remove();
                }
                _ => return,
            }
        }
    }

    /// Adds what can be delivered now, in order.
    fn sort_in(&mut self, mut message: Vec<u8>, ready: &mut Vec<Message>) -> Result<(), Broken> {
        let payload = message.split_off(HEADER);
        let lane = u32::from_le_bytes([message[0], message[1], message[2], message[3]]);
        let number = u64::from_le_bytes(message[4..12].try_into().map_err(|_| Broken)?);
        let entry = match self.lanes.entry(lane) {
            Entry::Occupied(it) => it.into_mut(),
            Entry::Vacant(it) => it.insert((0, BTreeMap::new())),
        };
        let (next, early) = entry;
        if number < *next || early.contains_key(&number) {
            return Err(Broken);
        }
        self.held += payload.len();
        early.insert(number, payload);
        while let Some(payload) = early.remove(next) {
            *next += 1;
            self.held -= payload.len();
            ready.push((lane, payload));
        }
        Ok(())
    }
}

enum Event {
    Opened(u64, oneshot::Sender<()>),
    Part(u64, u64, Bytes),
}

async fn read_stream(mut stream: RecvStream, events: mpsc::Sender<Event>) {
    let index = stream.id().index();
    let (stop, mut stopped) = oneshot::channel();
    let _ = events.send(Event::Opened(index, stop)).await;
    loop {
        let chunk = tokio::select! {
            chunk = stream.read_chunk(usize::MAX, false) => chunk,
            _ = &mut stopped => {
                let _ = stream.stop(VarInt::from_u32(0));
                return;
            }
        };
        let Ok(Some(chunk)) = chunk else { return };
        let part = Event::Part(index, chunk.offset, chunk.bytes);
        if events.send(part).await.is_err() {
            return;
        }
    }
}

/// Takes everything that the other side sends, and writes it into the pipe.
async fn receive(
    connection: &Connection,
    pipe: &mut (impl AsyncWrite + Unpin),
    largest: usize,
) -> io::Result<()> {
    let (events, mut happened) = mpsc::channel(256);
    let mut receiver = Receiver::new(largest);
    let mut streams = JoinSet::new();
    loop {
        let messages = tokio::select! {
            stream = connection.accept_uni() => {
                while streams.try_join_next().is_some() {}
                streams.spawn(read_stream(stream?, events.clone()));
                continue;
            }
            datagram = connection.read_datagram() => receiver.datagram(datagram?),
            Some(event) = happened.recv() => match event {
                Event::Opened(stream, stop) => {
                    receiver.opened(stream, stop);
                    continue;
                }
                Event::Part(stream, offset, part) => receiver.part(stream, offset, &part),
            },
        };
        let messages = messages.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
        for (lane, payload) in messages? {
            write_message(pipe, lane, &payload).await?;
        }
    }
}

/// Carries messages between a pipe and a connection until either side ends. `end` is the
/// stream on which the client has asked for this. It carries nothing more and lasts as
/// long as this does. A connection can do this only once.
pub async fn carry(
    connection: Connection,
    (mut to_other, mut from_other): (SendStream, RecvStream),
    pipe: impl AsyncRead + AsyncWrite,
    largest: usize,
) -> io::Result<()> {
    let (mut from_pipe, mut to_pipe) = tokio::io::split(pipe);
    let there = async {
        let mut sender = Sender::new(connection.clone());
        while let Some((lane, payload)) = read_message(&mut from_pipe).await? {
            sender.send(lane, &payload).await;
        }
        Ok(())
    };
    let ended = tokio::select! {
        ended = there => ended,
        ended = receive(&connection, &mut to_pipe, largest) => ended,
        // It ends or it breaks. Both mean that the other side has finished.
        _ = from_other.read_u8() => Ok(()),
    };
    let _ = to_other.finish();
    let _ = to_pipe.shutdown().await;
    ended
}

/// Returns nothing at the end of the pipe.
pub async fn read_message(pipe: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Message>> {
    let length = match pipe.read_u32_le().await {
        Ok(length) => length as usize,
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    };
    if length > LARGEST_FROM_HOST - HEADER {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let lane = pipe.read_u32_le().await?;
    let mut payload = vec![0; length];
    pipe.read_exact(&mut payload).await?;
    Ok(Some((lane, payload)))
}

pub async fn write_message(
    pipe: &mut (impl AsyncWrite + Unpin),
    lane: u32,
    payload: &[u8],
) -> io::Result<()> {
    let mut message = Vec::with_capacity(8 + payload.len());
    message.extend(
        u32::try_from(payload.len())
            .map_err(io::Error::other)?
            .to_le_bytes(),
    );
    message.extend(lane.to_le_bytes());
    message.extend(payload);
    pipe.write_all(&message).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const LARGEST: usize = 1 << 20;

    fn payload(length: usize) -> Vec<u8> {
        (0..length)
            .map(|at| (at * 7 % 251).to_le_bytes()[0])
            .collect()
    }

    /// The parts as QUIC would give them, and the repair datagrams.
    fn sent(stream: u64, message: &[u8]) -> (Vec<(u64, Vec<u8>)>, Vec<Bytes>) {
        let parts = message.chunks(SHARD).enumerate();
        let parts = parts.map(|(number, part)| ((number * SHARD) as u64, part.to_vec()));
        let datagram = |(number, shard): (usize, Vec<u8>)| {
            let mut datagram = stream.to_le_bytes().to_vec();
            datagram.extend(&message[HEADER - 4..HEADER]);
            datagram.extend((number as u16).to_le_bytes());
            datagram.extend(shard);
            datagram.into()
        };
        let repair = repair_shards(message).into_iter().enumerate();
        (parts.collect(), repair.map(datagram).collect())
    }

    #[test]
    fn lost_parts_are_repaired() {
        for (length, lost) in [
            (100, vec![0]),
            (SHARD - HEADER, vec![0]),
            (5_000, vec![0, 4]),
            (120_000, vec![3, 90, 91, 117]),
        ] {
            let payload = payload(length);
            let (parts, repair) = sent(0, &with_header(7, 0, &payload));
            let mut receiver = Receiver::new(LARGEST);
            for (number, (offset, part)) in parts.iter().enumerate() {
                if !lost.contains(&number) {
                    assert_eq!(receiver.part(0, *offset, part), Ok(vec![]), "{length}");
                }
            }
            let mut messages = Vec::new();
            for datagram in repair.into_iter().rev() {
                messages.extend(receiver.datagram(datagram).unwrap());
            }
            assert_eq!(messages, [(7, payload)], "{length}");
            assert_eq!(receiver.held, 0);
        }
    }

    #[test]
    fn a_lane_keeps_its_order_and_does_not_wait_for_others() {
        let mut receiver = Receiver::new(LARGEST);
        let mut arrives = |stream, lane, number| {
            let message = with_header(lane, number, &[stream as u8]);
            receiver.part(stream, 0, &message).unwrap()
        };
        assert_eq!(arrives(1, 5, 1), []);
        assert_eq!(arrives(2, 6, 0), [(6, vec![2])]);
        assert_eq!(arrives(0, 5, 0), [(5, vec![0]), (5, vec![1])]);
    }

    #[test]
    fn a_message_without_loss_needs_no_repair() {
        let payload = payload(300_000);
        let (mut parts, repair) = sent(0, &with_header(1, 0, &payload));
        assert!(repair.is_empty());
        let mut receiver = Receiver::new(LARGEST);
        // The header comes last.
        parts.reverse();
        let mut messages = Vec::new();
        for (offset, part) in parts {
            messages.extend(receiver.part(0, offset, &part).unwrap());
        }
        assert_eq!(messages, [(1, payload)]);
    }

    #[test]
    fn repair_data_for_a_finished_message_changes_nothing() {
        let mut receiver = Receiver::new(LARGEST);
        for stream in 0..5_000 {
            let (parts, repair) = sent(stream, &with_header(1, stream, b"text"));
            assert_eq!(receiver.part(stream, 0, &parts[0].1).unwrap().len(), 1);
            for datagram in repair {
                assert_eq!(receiver.datagram(datagram), Ok(vec![]));
            }
        }
        let (_, late) = sent(0, &with_header(1, 0, b"text"));
        assert_eq!(receiver.datagram(late[0].clone()), Ok(vec![]));
        assert!(receiver.arriving.len() <= 2 * STREAMS as usize + 1);
        assert_eq!(receiver.held, 0);
    }

    #[test]
    fn a_hostile_side_cannot_fill_the_memory() {
        let too_long = with_header(1, 0, &payload(2 * SHARD));
        let mut receiver = Receiver::new(SHARD);
        assert_eq!(receiver.part(0, 0, &too_long[..SHARD]), Err(Broken));
        assert_eq!(receiver.part(1, 1 << 40, b"x"), Err(Broken));

        // Many messages that never end, or whose turn never comes.
        let mut receiver = Receiver::new(LARGEST);
        let message = with_header(1, 1, &payload(LARGEST / 2));
        assert_eq!(receiver.part(0, 0, &message), Ok(vec![]));
        let half = &message[..LARGEST / 2];
        let results = (1..9).map(|stream| receiver.part(stream, 0, half));
        assert!(results.into_iter().any(|result| result == Err(Broken)));
    }

    #[test]
    fn nonsense_in_datagrams_is_refused() {
        let message = with_header(1, 0, &payload(5_000));
        let (parts, repair) = sent(0, &message);
        let changed = |at: usize, to: u8| {
            let mut datagram = repair[0].to_vec();
            datagram[at] = to;
            Bytes::from(datagram)
        };
        let mut receiver = Receiver::new(LARGEST);
        assert_eq!(receiver.part(0, 0, &parts[0].1), Ok(vec![]));
        assert_eq!(receiver.datagram(changed(8, 1)), Err(Broken), "length");
        assert_eq!(receiver.datagram(changed(12, 200)), Err(Broken), "number");
        assert_eq!(receiver.datagram(repair[0].slice(..200)), Err(Broken));
        assert_eq!(receiver.datagram(Bytes::from_static(b"short")), Err(Broken));
        // Far in the future, which must not make anything grow.
        assert_eq!(receiver.datagram(changed(6, 1)), Ok(vec![]));
        assert_eq!(receiver.arriving.len(), 1);
    }
}
