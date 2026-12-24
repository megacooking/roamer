//! The real agent and the real client, over real QUIC, with a fake backend.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use async_trait::async_trait;
use roamer_core::agent::{fake::FakeBackend, server::Agent, store::Store};
use roamer_core::client::{
    Client, ClientError,
    viewer::{Backend, OnShown, ViewError, Viewer, show, through_local_port, viewers},
};
use roamer_protocol::{
    frame::{self, FrameError, MAX_REPLY},
    identity::{Fingerprint, Identity},
    lanes::{read_message, write_message},
    message::{Connection, Open, Refusal, Request, Session, SessionId},
    pairing::{Code, MAX_ATTEMPTS, Rejected},
    transport::{self, Expect, IDLE_TIMEOUT, SERVER_NAME},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UdpSocket},
};

const LOCAL: (Ipv4Addr, u16) = (Ipv4Addr::LOCALHOST, 0);

struct Host {
    agent: Arc<Agent>,
    store: Store,
    address: String,
    directory: TempDir,
}

impl Host {
    fn start() -> Self {
        let apps = [
            ("editor", "Editor"),
            ("terminal", "Terminal"),
            ("secret", "Secret"),
        ];
        Self::start_with(FakeBackend::new(&apps))
    }

    fn start_with(backend: FakeBackend) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("agent")).unwrap();
        for app in ["editor", "terminal", "not-installed"] {
            store.publish(app.parse().unwrap()).unwrap();
        }
        let agent = Agent::bind(store.clone(), Arc::new(backend), LOCAL.into(), "box".into());
        let agent = Arc::new(agent.unwrap());
        let running = agent.clone();
        tokio::spawn(async move { running.run().await });
        Self {
            address: agent.address().unwrap().to_string(),
            agent,
            store,
            directory,
        }
    }

    fn fingerprint(&self) -> Fingerprint {
        self.store.identity().unwrap().fingerprint()
    }

    async fn pair(&self, me: &Identity, code: Code) -> Result<Fingerprint, ClientError> {
        let paired = Client::pair(me, &self.address, code, "laptop".into()).await?;
        assert_eq!(paired.1.host_name, "box");
        Ok(paired.0)
    }

    async fn paired_client(&self) -> (Identity, Client) {
        let me = Identity::generate().unwrap();
        let code = self.store.offer_pairing().unwrap();
        let pin = self.pair(&me, code).await.unwrap();
        assert_eq!(pin, self.fingerprint());
        let client = Client::connect(&me, &self.address, pin).await.unwrap();
        (me, client)
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.directory.path().join("agent").join(name)
    }
}

fn copy(code: &Code) -> Code {
    Code::parse(&code.show()).unwrap()
}

/// A valid code that differs from `code`.
fn wrong(code: &Code) -> Code {
    let shown = code.show();
    let first = if shown.starts_with('7') { "8" } else { "7" };
    Code::parse(&format!("{first}{}", &shown[1..])).unwrap()
}

fn is_rejected<T>(result: &Result<T, ClientError>) -> bool {
    matches!(
        result,
        Err(ClientError::Pairing(Rejected) | ClientError::Refused(Refusal::PairingRejected))
    )
}

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(result: Result<T, ClientError>, expected: &Refusal) {
    match result {
        Err(ClientError::Refused(refusal)) => assert_eq!(&refusal, expected),
        other => panic!("expected {expected:?}, got {other:?}"),
    }
}

#[tokio::test]
async fn pair_list_launch_disconnect_return_and_close() {
    let host = Host::start();
    let (me, client) = host.paired_client().await;

    let apps = client.apps().await.unwrap();
    let names: Vec<_> = apps.iter().map(|app| app.name.as_str()).collect();
    assert_eq!(
        names,
        ["Editor", "Terminal"],
        "only published, installed apps"
    );

    let session = client
        .launch("editor".parse().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(session.connection.backend, "fake");
    let mut tunnel = BufReader::new(client.tunnel(session.id.clone()).await.unwrap());
    let mut line = String::new();
    tunnel.read_line(&mut line).await.unwrap();
    assert_eq!(line, "connection 1\n");
    tunnel.write_all(b"hello\n").await.unwrap();
    line.clear();
    tunnel.read_line(&mut line).await.unwrap();
    assert_eq!(line, "hello\n");
    drop(tunnel);
    client.disconnect().await;

    let client = Client::connect(&me, &host.address, host.fingerprint())
        .await
        .unwrap();
    assert_eq!(
        client.sessions().await.unwrap(),
        std::slice::from_ref(&session)
    );
    let mut tunnel = BufReader::new(client.tunnel(session.id.clone()).await.unwrap());
    line.clear();
    tunnel.read_line(&mut line).await.unwrap();
    assert_eq!(line, "connection 2\n", "the same session, connected again");

    let unconfirmed = client.close(session.id.clone(), false).await;
    assert_refused(unconfirmed, &Refusal::CloseNotConfirmed);
    assert_eq!(client.sessions().await.unwrap().len(), 1);
    client.close(session.id.clone(), true).await.unwrap();
    assert!(client.sessions().await.unwrap().is_empty());
    let gone = Refusal::UnknownSession {
        session: session.id.clone(),
    };
    assert_refused(client.close(session.id.clone(), true).await, &gone);
    assert_refused(client.tunnel(session.id).await, &gone);
}

#[tokio::test]
async fn unknown_and_unpublished_apps_look_the_same() {
    let host = Host::start();
    let (_, client) = host.paired_client().await;
    // One does not exist, one is not published, and one is published but not installed.
    for name in ["nonsense", "secret", "not-installed"] {
        let app = name.parse().unwrap();
        let result = client.launch(name.parse().unwrap(), false).await;
        assert_refused(result, &Refusal::UnknownApp { app });
    }
    assert!(client.sessions().await.unwrap().is_empty());
}

#[tokio::test]
async fn unpublishing_counts_at_once() {
    let host = Host::start();
    let (_, client) = host.paired_client().await;
    let app = "editor".parse().unwrap();
    host.store.unpublish(&app).unwrap();
    assert_eq!(client.apps().await.unwrap().len(), 1);
    let result = client.launch(app.clone(), false).await;
    assert_refused(result, &Refusal::UnknownApp { app });
}

#[tokio::test]
async fn an_unpaired_client_can_do_nothing() {
    let host = Host::start();
    let (_, friend) = host.paired_client().await;
    let session = friend
        .launch("editor".parse().unwrap(), false)
        .await
        .unwrap();

    let me = Identity::generate().unwrap();
    let client = Client::connect(&me, &host.address, host.fingerprint())
        .await
        .unwrap();
    let refusal = Refusal::NotPaired;
    assert_refused(client.apps().await, &refusal);
    assert_refused(client.sessions().await, &refusal);
    assert_refused(
        client.launch("editor".parse().unwrap(), true).await,
        &refusal,
    );
    assert_refused(client.tunnel(session.id.clone()).await, &refusal);
    assert_refused(client.close(session.id, true).await, &refusal);
    assert_eq!(friend.sessions().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_wrong_code_fails_and_the_right_one_still_works() {
    let host = Host::start();
    let me = Identity::generate().unwrap();
    let code = host.store.offer_pairing().unwrap();
    assert!(is_rejected(&host.pair(&me, wrong(&code)).await));
    assert!(host.store.clients().unwrap().is_empty());
    host.pair(&me, code).await.unwrap();
    let clients = host.store.clients().unwrap();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].name, "laptop");
}

#[tokio::test]
async fn too_many_wrong_codes_end_the_right_one() {
    let host = Host::start();
    let me = Identity::generate().unwrap();
    let code = host.store.offer_pairing().unwrap();
    for _ in 0..MAX_ATTEMPTS {
        assert!(is_rejected(&host.pair(&me, wrong(&code)).await));
    }
    assert!(is_rejected(&host.pair(&me, code).await));
    assert!(host.store.clients().unwrap().is_empty());
}

#[tokio::test]
async fn hanging_up_early_still_costs_an_attempt() {
    let host = Host::start();
    let me = Identity::generate().unwrap();
    let code = host.store.offer_pairing().unwrap();
    for _ in 0..MAX_ATTEMPTS {
        let (_endpoint, connection) = raw_connection(&me, &host.address).await;
        let (_, request) = roamer_protocol::pairing::ClientPairing::start(copy(&code)).unwrap();
        let (mut send, mut receive) = connection.open_bi().await.unwrap();
        let open = Open::Request(Request::Pair {
            client_name: String::new(),
            credential_request: request,
        });
        frame::write(&mut send, &open).await.unwrap();
        let answer: Result<serde_json::Value, Refusal> =
            frame::read(&mut receive, MAX_REPLY).await.unwrap();
        assert!(answer.is_ok());
    }
    assert!(is_rejected(&host.pair(&me, code).await));
}

#[tokio::test]
async fn a_code_expires() {
    let host = Host::start();
    let me = Identity::generate().unwrap();
    let code = host.store.offer_pairing().unwrap();
    let path = host.file("pairing.json");
    let json = std::fs::read_to_string(&path).unwrap();
    assert!(
        !json.contains(&code.show()),
        "the code itself is not stored"
    );
    let mut offer: serde_json::Value = serde_json::from_str(&json).unwrap();
    offer["expires_at"] = 1.into();
    std::fs::write(&path, offer.to_string()).unwrap();
    assert!(is_rejected(&host.pair(&me, code).await));
}

#[tokio::test]
async fn a_code_works_once_and_a_new_code_replaces_it() {
    let host = Host::start();
    let me = Identity::generate().unwrap();
    assert!(
        is_rejected(&host.pair(&me, Code::generate()).await),
        "no code yet"
    );
    let first = host.store.offer_pairing().unwrap();
    let second = host.store.offer_pairing().unwrap();
    assert!(is_rejected(&host.pair(&me, first).await));
    host.pair(&me, copy(&second)).await.unwrap();
    let other = Identity::generate().unwrap();
    assert!(is_rejected(&host.pair(&other, second).await));
}

#[tokio::test]
async fn someone_in_the_middle_who_passes_everything_on_cannot_pair() {
    let host = Host::start();
    let middle = Identity::generate().unwrap();
    let config = transport::server_config(&middle).unwrap();
    let trap = quinn::Endpoint::server(config, LOCAL.into()).unwrap();
    let trap_address = trap.local_addr().unwrap().to_string();
    let host_address = host.address.clone();
    tokio::spawn(async move {
        let victim = trap.accept().await.unwrap().await.unwrap();
        let (_endpoint, onward) = raw_connection(&middle, &host_address).await;
        let (victim_send, victim_receive) = victim.accept_bi().await.unwrap();
        let (host_send, host_receive) = onward.open_bi().await.unwrap();
        let mut a = tokio::io::join(victim_receive, victim_send);
        let mut b = tokio::io::join(host_receive, host_send);
        let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
    });
    let me = Identity::generate().unwrap();
    let code = host.store.offer_pairing().unwrap();
    let result = Client::pair(&me, &trap_address, code, "laptop".into()).await;
    assert!(is_rejected(&result), "{result:?}");
    assert!(host.store.clients().unwrap().is_empty());
}

#[tokio::test]
async fn a_host_with_another_certificate_is_not_trusted() {
    let host = Host::start();
    let (me, _) = host.paired_client().await;
    let impostor = Host::start();
    let result = Client::connect(&me, &impostor.address, host.fingerprint()).await;
    assert!(
        matches!(result, Err(ClientError::WrongHost { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn unpairing_ends_an_open_tunnel() {
    let host = Host::start();
    let (me, client) = host.paired_client().await;
    let session = client
        .launch("editor".parse().unwrap(), false)
        .await
        .unwrap();
    let mut tunnel = client.tunnel(session.id).await.unwrap();
    assert!(host.store.unpair(&me.fingerprint().to_string()).unwrap());
    let mut rest = Vec::new();
    let ended = tunnel.read_to_end(&mut rest);
    let ended = tokio::time::timeout(Duration::from_secs(5), ended).await;
    assert!(ended.expect("the tunnel must end").is_err());
}

#[tokio::test]
async fn taking_over_needs_a_yes() {
    let backend = FakeBackend::new(&[("editor", "Editor")]).in_use_by("alex");
    let host = Host::start_with(backend);
    let (_, client) = host.paired_client().await;
    let app = || "editor".parse().unwrap();
    let user = "alex".to_owned();
    assert_refused(
        client.launch(app(), false).await,
        &Refusal::HostInUse { user },
    );
    client.launch(app(), true).await.unwrap();
}

#[tokio::test]
async fn both_sides_explain_a_version_mismatch() {
    // A client from the future talks to this agent.
    let host = Host::start();
    let me = Identity::generate().unwrap();
    let (_endpoint, connection) = raw_connection(&me, &host.address).await;
    let (mut send, mut receive) = connection.open_bi().await.unwrap();
    let request = br#"{"version":2,"body":{"new_thing":{}}}"#;
    send.write_all(&(request.len() as u32).to_be_bytes())
        .await
        .unwrap();
    send.write_all(request).await.unwrap();
    let length = receive.read_u32().await.unwrap() as usize;
    let mut reply = vec![0; length];
    receive.read_exact(&mut reply).await.unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["version"], 1);
    let detail = reply["body"]["Err"]["bad_request"]["detail"]
        .as_str()
        .unwrap();
    assert!(detail.contains("incompatible versions"), "{detail}");

    // This client talks to an agent from the future.
    let future = Identity::generate().unwrap();
    let config = transport::server_config(&future).unwrap();
    let endpoint = quinn::Endpoint::server(config, LOCAL.into()).unwrap();
    let address = endpoint.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let connection = endpoint.accept().await.unwrap().await.unwrap();
        let (mut send, _receive) = connection.accept_bi().await.unwrap();
        let reply = br#"{"version":2,"body":{"new_reply":{}}}"#;
        send.write_all(&(reply.len() as u32).to_be_bytes())
            .await
            .unwrap();
        send.write_all(reply).await.unwrap();
        connection.closed().await;
    });
    let client = Client::connect(&me, &address, future.fingerprint())
        .await
        .unwrap();
    let error = client.apps().await.unwrap_err();
    let expected = FrameError::IncompatibleVersion { theirs: 2 }.to_string();
    assert_eq!(error.to_string(), expected);
}

#[tokio::test]
async fn a_stopped_agent_is_noticed_at_once() {
    let host = Host::start();
    let (_, client) = host.paired_client().await;
    host.agent.stop().await;
    let started = Instant::now();
    assert!(matches!(client.apps().await, Err(ClientError::Lost(_))));
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// The cable is pulled: nothing says goodbye, and packets just stop.
#[tokio::test]
async fn a_dropped_connection_keeps_the_session() {
    let host = Host::start();
    let (me, client) = host.paired_client().await;
    client.disconnect().await;
    let (cable, address) = Cable::plug_in(&host.address).await;
    let client = Client::connect(&me, &address, host.fingerprint())
        .await
        .unwrap();
    let session = client
        .launch("editor".parse().unwrap(), false)
        .await
        .unwrap();
    let mut tunnel = client.tunnel(session.id.clone()).await.unwrap();
    cable.pull();

    let mut rest = Vec::new();
    let ended = tunnel.read_to_end(&mut rest);
    let ended = tokio::time::timeout(IDLE_TIMEOUT + Duration::from_secs(5), ended).await;
    assert!(ended.expect("the client must notice").is_err());

    let client = Client::connect(&me, &host.address, host.fingerprint())
        .await
        .unwrap();
    assert_eq!(
        client.sessions().await.unwrap(),
        std::slice::from_ref(&session)
    );
    let mut tunnel = BufReader::new(client.tunnel(session.id).await.unwrap());
    let mut line = String::new();
    tunnel.read_line(&mut line).await.unwrap();
    assert_eq!(line, "connection 2\n");
}

/// Sends this many bytes and wants them back.
struct EchoViewer(usize);

#[async_trait]
impl Viewer for EchoViewer {
    fn backend(&self) -> &str {
        "fake"
    }

    async fn ready(&self, _: &Connection) -> Result<(), ViewError> {
        Ok(())
    }

    async fn view(
        &self,
        client: &Client,
        session: &Session,
        connection: &Connection,
        shown: OnShown,
    ) -> Result<(), ViewError> {
        assert_eq!(connection.details["greeting"], "Editor");
        through_local_port(client, session, shown, |local| self.echo(local)).await
    }
}

impl EchoViewer {
    async fn echo(&self, local: SocketAddr) -> Result<(), ViewError> {
        assert!(local.ip().is_loopback());
        let mut stream = BufReader::new(TcpStream::connect(local).await.unwrap());
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("connection "));
        let sent: Vec<_> = (0..self.0).map(|number| number as u8).collect();
        stream.write_all(&sent).await.unwrap();
        let mut back = vec![0; self.0];
        stream.read_exact(&mut back).await.unwrap();
        assert!(back == sent);
        Ok(())
    }
}

#[tokio::test]
async fn a_viewer_reaches_the_session_through_a_local_port() {
    let host = Host::start();
    let (_, client) = host.paired_client().await;
    let session = client
        .launch("editor".parse().unwrap(), false)
        .await
        .unwrap();
    for (bytes, expected) in [(5_000, false), (50_000, true)] {
        let shown = Arc::new(AtomicBool::new(false));
        let (viewer, told) = (Box::new(EchoViewer(bytes)), shown.clone());
        show(&client, &session, &[viewer], move || {
            told.store(true, Ordering::Relaxed);
        })
        .await
        .unwrap();
        let shown = shown.load(Ordering::Relaxed);
        assert_eq!(shown, expected, "after {bytes} bytes");
    }
    assert_eq!(
        client.sessions().await.unwrap().len(),
        1,
        "leaving only disconnects"
    );

    let rdp = viewers(host.fingerprint(), Some(Backend::Rdp));
    let refused = show(&client, &session, &rdp, || ()).await;
    assert!(
        matches!(refused, Err(ViewError::NotOffered(Backend::Rdp))),
        "{refused:?}"
    );
}

async fn editor(client: &Client) -> SessionId {
    let launched = client.launch("editor".parse().unwrap(), false).await;
    launched.unwrap().id
}

/// Sends messages on some lanes through a session that repeats them, and checks what
/// comes back.
async fn repeat_messages(client: &Client, session: SessionId) {
    let streaming = client.stream(session).await.unwrap();
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let carrying = tokio::spawn(streaming.carry(theirs));
    let (mut from_host, mut to_host) = tokio::io::split(ours);
    let message = |lane: u32, number: usize| -> Vec<u8> {
        let length = [0, 90, 3_000, 40_000, 300_000][(number + lane as usize) % 5];
        (0..length).map(|at| (at * 31 + number) as u8).collect()
    };
    let (lanes, count) = ([0, 7, u32::MAX], 60);
    let sending = async {
        for number in 0..count {
            for lane in lanes {
                let message = message(lane, number);
                write_message(&mut to_host, lane, &message).await.unwrap();
            }
        }
    };
    let receiving = async {
        let mut next = lanes.map(|lane| (lane, 0));
        for _ in 0..count * lanes.len() {
            let received = read_message(&mut from_host).await.unwrap();
            let (lane, payload) = received.unwrap();
            let next = next.iter_mut().find(|it| it.0 == lane).unwrap();
            assert!(payload == message(lane, next.1), "{next:?}");
            next.1 += 1;
        }
    };
    let both = async { tokio::join!(sending, receiving) };
    let done = tokio::time::timeout(Duration::from_secs(60), both).await;
    done.expect("nothing is lost forever");
    drop((from_host, to_host));
    carrying.await.unwrap().unwrap();
}

#[tokio::test]
async fn messages_arrive_whole_and_in_order() {
    let host = Host::start();
    let (_, client) = host.paired_client().await;
    let session = editor(&client).await;
    repeat_messages(&client, session.clone()).await;
    // A second time would mix up the lanes.
    let again = client.stream(session).await;
    assert!(matches!(
        again,
        Err(ClientError::Refused(Refusal::BadRequest { .. }))
    ));
    assert_eq!(client.sessions().await.unwrap().len(), 1);
}

#[tokio::test]
async fn messages_arrive_over_a_network_that_loses_packets() {
    let host = Host::start();
    let (me, _) = host.paired_client().await;
    let (_cable, address) = Cable::plug_in_bad(&host.address, 20).await;
    let client = Client::connect(&me, &address, host.fingerprint()).await;
    let client = client.unwrap();
    let session = editor(&client).await;
    repeat_messages(&client, session).await;
}

#[tokio::test]
async fn unpairing_also_ends_the_messages() {
    let host = Host::start();
    let (me, client) = host.paired_client().await;
    let session = editor(&client).await;
    let unknown = client.stream("nobody-1".parse().unwrap()).await;
    assert!(matches!(
        unknown,
        Err(ClientError::Refused(Refusal::UnknownSession { .. }))
    ));
    let streaming = client.stream(session).await.unwrap();
    let (_ours, theirs) = tokio::io::duplex(1024);
    assert!(host.store.unpair(&me.fingerprint().to_string()).unwrap());
    let ended = tokio::time::timeout(Duration::from_secs(5), streaming.carry(theirs)).await;
    assert!(ended.is_ok(), "the messages still flow");
}

async fn raw_connection(me: &Identity, address: &str) -> (quinn::Endpoint, quinn::Connection) {
    let (config, _) = transport::client_config(me, Expect::Unknown).unwrap();
    let endpoint = quinn::Endpoint::client(LOCAL.into()).unwrap();
    let connecting = endpoint.connect_with(config, address.parse().unwrap(), SERVER_NAME);
    let connection = connecting.unwrap().await.unwrap();
    (endpoint, connection)
}

/// Passes UDP packets on until it is pulled.
struct Cable(tokio::task::JoinHandle<()>);

impl Cable {
    async fn plug_in(host: &str) -> (Self, String) {
        Self::plug_in_bad(host, u32::MAX).await
    }

    /// Loses one of so many packets on the way back, once the connection stands.
    async fn plug_in_bad(host: &str, loses: u32) -> (Self, String) {
        let near = UdpSocket::bind(LOCAL).await.unwrap();
        let far = UdpSocket::bind(LOCAL).await.unwrap();
        far.connect(host).await.unwrap();
        let address = near.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            let (mut out, mut back) = (vec![0; 65536], vec![0; 65536]);
            let (mut client, mut count) = (None, 0_u32);
            loop {
                tokio::select! {
                    Ok((size, from)) = near.recv_from(&mut out) => {
                        client = Some(from);
                        let _ = far.send(&out[..size]).await;
                    }
                    Ok(size) = far.recv(&mut back) => if let Some(client) = client {
                        count += 1;
                        if count < 20 || !count.is_multiple_of(loses) {
                            let _ = near.send_to(&back[..size], client).await;
                        }
                    }
                }
            }
        });
        (Self(task), address)
    }

    fn pull(self) {
        self.0.abort();
    }
}
