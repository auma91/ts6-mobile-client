#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU64,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use ts6_connection_probe::direct::{Direct, parse_port};
use ts6_session::{ports::Clock, transport::Attempt};
use tsclient_rs::{
    AbortSignal, AddrResolver, Client, ClientOptions, ClientStatus, ClientUpdateProperties, Error,
    ResolvedAddr, ViewStatus, generate_identity,
};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
struct Elapsed(Instant);
impl Clock for Elapsed {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
    }
}

#[derive(Clone, Copy)]
enum Profile {
    Direct,
    LoopbackOnly,
}

impl Profile {
    fn prefix(self) -> &'static str {
        match self {
            Self::Direct => "",
            Self::LoopbackOnly => "loopback-only-v1\n",
        }
    }
}

fn destination(text: &str, profile: Profile) -> Option<SocketAddr> {
    let target = match profile {
        Profile::Direct => {
            let target = text.parse::<SocketAddr>().ok()?;
            if !target.is_ipv4() || target.ip().is_loopback() || target.to_string() != text {
                return None;
            }
            target
        }
        Profile::LoopbackOnly => {
            let port = parse_port(text)?;
            if port.to_string() != text {
                return None;
            }
            SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()))
        }
    };
    let attempt = Attempt {
        server: NonZeroU64::MIN,
        epoch: NonZeroU64::MIN,
    };
    let preview = Direct::preview(attempt, target, Elapsed(Instant::now()), 5000).ok()?;
    (preview.endpoint() == target).then_some(target)
}

// No SRV, nickname search, TSDNS, redirect or second candidate.
struct ExactPeer(SocketAddr);
#[async_trait::async_trait]
impl AddrResolver for ExactPeer {
    async fn resolve(
        &self,
        addr: &str,
        _: Option<&AbortSignal>,
    ) -> Result<Vec<ResolvedAddr>, Error> {
        if addr != self.0.to_string() {
            return Err(Error::NotConnected);
        }
        Ok(vec![ResolvedAddr {
            addr: self.0.to_string(),
            source: "direct".into(),
            expiry: Instant::now() + Duration::from_secs(15),
        }])
    }
}

fn describe(e: Error) -> &'static str {
    match e {
        Error::Handshake(_) => "handshake",
        Error::CryptoInit(_) => "crypto",
        Error::ServerError { .. } => "server",
        Error::CommandTimeout { .. } => "command-timeout",
        Error::NotConnected => "disconnected",
        Error::InvalidAddress(_) => "invalid-address",
        Error::Removed(_) => "removed",
        _ => "transport",
    }
}
mod channel;
mod discover;
mod lab;
mod state;
use std::io::IsTerminal;
use std::sync::{
    Arc,
    atomic::{AtomicI32, Ordering},
};
use tsclient_rs::{Event, Patch};
type Run = Result<(), &'static str>;

#[derive(Default, Clone)]
struct Mute(Arc<AtomicI32>);
impl Mute {
    fn install(&self, client: &Client) {
        let seen = self.0.clone();
        client.on_client_updated(Arc::new(move |event| {
            if let Event::ClientUpdated(change) = event
                && change.id > 0
                && matches!(change.changes.input_muted, Patch::Set(true))
            {
                let _ = seen.compare_exchange(
                    change.id,
                    -change.id,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }));
    }
    async fn observe(&self, client: &Client, me: i32, room: NonZeroU64) -> Run {
        self.0.store(me, Ordering::Release);
        client
            .update_client(&ClientUpdateProperties {
                input_muted: Some(true),
                input_hardware: Some(false),
                output_hardware: Some(false),
                ..Default::default()
            })
            .await
            .map_err(describe)?;
        println!("mute_update=true");
        timeout(Duration::from_millis(1600), async {
            loop {
                if client.status() != ClientStatus::Connected
                    || client.view_status() != ViewStatus::Live
                    || client.channel_id() != room.get()
                    || client.client_id() != me
                {
                    return Err("mute_scope");
                }
                if client.self_client().is_some_and(|c| {
                    c.id == me && c.channel_id == room.get() && c.input_muted == Some(true)
                }) {
                    println!(
                        "own_mute_seen=true update_event={}",
                        self.0.load(Ordering::Acquire) == -me
                    );
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| "mute_timeout")?
    }
}

async fn welcome(client: &mut Client) -> Run {
    println!("step=connect");
    client.connect().await.map_err(describe)?;
    client.wait_connected(None).await.map_err(describe)?;
    if client.status() != ClientStatus::Connected {
        return Err("disconnected");
    }
    let caps = client.server_capabilities();
    let major = match caps.major {
        3 => 3,
        6 => 6,
        _ => 0,
    };
    println!("login=true major={major}");
    if caps.host_message_mode == 3 {
        return Err("host_quit");
    }
    client.wait_view_ready(None).await.map_err(describe)?;
    if client.view_status() != ViewStatus::Live {
        return Err("view");
    }
    println!("welcome=true");
    Ok(())
}

fn read(input: impl Read) -> Option<(SocketAddr, Zeroizing<String>)> {
    let mut record = Zeroizing::new(String::with_capacity(2049));
    input.take(2049).read_to_string(&mut record).ok()?;
    credentials(&record, Profile::Direct)
}

fn scoped_record(input: impl Read, profile: Profile) -> Option<Zeroizing<String>> {
    let limit = 2304 + profile.prefix().len();
    let mut record = Zeroizing::new(String::with_capacity(limit + 1));
    input
        .take((limit + 1) as u64)
        .read_to_string(&mut record)
        .ok()?;
    (record.len() <= limit).then_some(record)
}

fn credentials(record: &str, profile: Profile) -> Option<(SocketAddr, Zeroizing<String>)> {
    if record.len() > 2048 {
        return None;
    }
    let (address, secret) = record.split_once('\n')?;
    if secret.is_empty() || secret.len() > 1024 || secret.chars().any(char::is_control) {
        return None;
    }
    Some((
        destination(address, profile)?,
        Zeroizing::new(secret.to_owned()),
    ))
}

fn disposable(
    peer: SocketAddr,
    mut secret: Zeroizing<String>,
) -> Option<(Client, NonZeroU64, Mute)> {
    let mut bytes = [0u8; 11];
    getrandom::getrandom(&mut bytes).ok()?;
    let handle = NonZeroU64::new(u64::from_be_bytes(bytes[3..].try_into().ok()?))?;
    let nick = format!("Rust-Test-{:02x}{:02x}{:02x}", bytes[0], bytes[1], bytes[2]);
    // Explicit private compatibility mode. SDK identification and normal SDK
    // verification only. No persisted identity, capture, relay, files or retries.
    let opts = ClientOptions {
        resolver: Some(Box::new(ExactPeer(peer))),
        reconnect: None,
        server_password: Some(std::mem::take(&mut *secret)),
        ..Default::default()
    };
    // The SDK may fall back to the original destination after resolution.
    // Give it the same numeric peer that ExactPeer allows.
    let client = Client::new(generate_identity(8), peer.to_string(), nick, opts);
    let mute = Mute::default();
    mute.install(&client);

    Some((client, handle, mute))
}

async fn close(client: &mut Client) -> bool {
    matches!(
        timeout(Duration::from_secs(3), client.disconnect()).await,
        Ok(Ok(()))
    ) && client.status() == ClientStatus::Disconnected
}

enum Invocation {
    Native,
    Discover(discover::Mode),
    Paired(lab::Mode, Profile),
    Login { chat: bool },
}

fn invocation(args: &[OsString]) -> Option<Invocation> {
    let (profile, flag) = match args {
        [flag] => (Profile::Direct, flag),
        [prefix, flag] if prefix == "--sdk-loopback-only" => (Profile::LoopbackOnly, flag),
        _ => return None,
    };
    match (profile, flag.to_str()?) {
        (Profile::LoopbackOnly, "--sdk-native-session") => Some(Invocation::Native),
        (_, "--sdk-discover-default-once") => {
            Some(Invocation::Discover(discover::Mode::Default(profile)))
        }
        (Profile::Direct, "--sdk-discover-whoami-once") => {
            Some(Invocation::Discover(discover::Mode::WhoAmI))
        }
        (Profile::LoopbackOnly, "--sdk-discover-whoami-once") => None,
        (Profile::Direct, "--sdk-defaults-once") => Some(Invocation::Login { chat: false }),
        (Profile::Direct, "--sdk-channel-once") => Some(Invocation::Login { chat: true }),
        _ => lab::Mode::from_flag(flag).map(|mode| Invocation::Paired(mode, profile)),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    std::panic::set_hook(Box::new(|_| eprintln!("internal failure")));
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if !cfg!(windows) || io::stdin().is_terminal() || io::stdout().is_terminal() {
        std::process::exit(2)
    }
    let chat = match invocation(&args) {
        Some(Invocation::Native) => {
            if let Err(stage) = lab::native::run().await {
                println!("stop={stage}");
                std::process::exit(6);
            }
            return;
        }
        Some(Invocation::Discover(mode)) => {
            if let Err(stage) = discover::run(mode).await {
                println!("stop={stage}");
                std::process::exit(6);
            }
            return;
        }
        Some(Invocation::Paired(mode, profile)) => {
            if let Err(stage) = lab::run(mode, profile).await {
                println!("stop={stage}");
                std::process::exit(6);
            }
            return;
        }
        Some(Invocation::Login { chat }) => chat,
        None => std::process::exit(2),
    };
    let (send, recv) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = send.send(channel::input(io::stdin().lock(), chat));
    });
    let Ok(Ok(Some(((peer, secret), plan)))) = timeout(Duration::from_secs(3), recv).await else {
        std::process::exit(3)
    };
    let Some((mut client, handle, mute)) = disposable(peer, secret) else {
        std::process::exit(4)
    };
    println!(
        "compatibility=tsclient-rs-0.4.0 identity=disposable build=sdk_defaults independent_pin=false"
    );
    let clock = Elapsed(Instant::now());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let result = match tokio::time::timeout_at(deadline, welcome(&mut client)).await {
        Ok(Ok(())) => state::admit(&client, handle, clock, &mute, deadline, plan).await,
        Ok(Err(e)) => Err(e),
        Err(_) => Err("deadline"),
    };
    if let Err(stage) = result {
        println!("stop={stage}")
    }
    let closed = close(&mut client).await;
    drop(client);
    println!("local_closed={closed} remote_slot=unconfirmed");
    if result.is_err() || !closed {
        std::process::exit(6)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_flag_only_prefixes_supported_lab_or_discovery_modes() {
        let parse = |args: &[&str]| {
            let args = args.iter().copied().map(OsString::from).collect::<Vec<_>>();
            invocation(&args)
        };
        let local = "--sdk-loopback-only";
        let default_discover = "--sdk-discover-default-once";
        let whoami = "--sdk-discover-whoami-once";
        assert!(matches!(
            parse(&[local, default_discover]),
            Some(Invocation::Discover(discover::Mode::Default(
                Profile::LoopbackOnly
            )))
        ));
        assert!(matches!(
            parse(&[default_discover]),
            Some(Invocation::Discover(discover::Mode::Default(
                Profile::Direct
            )))
        ));
        assert!(matches!(
            parse(&[whoami]),
            Some(Invocation::Discover(discover::Mode::WhoAmI))
        ));
        for flag in [
            "--sdk-lab-chat-once",
            "--sdk-lab-rejoin-once",
            #[cfg(feature = "lab-speech")]
            "--sdk-lab-voice-once",
            #[cfg(feature = "lab-speech")]
            "--sdk-lab-conversation-once",
        ] {
            assert!(matches!(
                parse(&[local, flag]),
                Some(Invocation::Paired(_, Profile::LoopbackOnly))
            ));
            assert!(matches!(
                parse(&[flag]),
                Some(Invocation::Paired(_, Profile::Direct))
            ));
        }
        for args in [
            &[local][..],
            &[default_discover, local],
            &[local, default_discover, local],
            &[local, whoami],
            &[whoami, local],
            &[local, "--sdk-defaults-once"],
            &[local, "--sdk-channel-once"],
            #[cfg(not(feature = "lab-speech"))]
            &[local, "--sdk-lab-voice-once"],
            #[cfg(not(feature = "lab-speech"))]
            &[local, "--sdk-lab-conversation-once"],
        ] {
            assert!(parse(args).is_none());
        }
    }

    #[tokio::test]
    async fn loopback_port_and_resolver_allow_only_one_numeric_peer() {
        for (port, expected) in [("1", 1), ("9987", 9987), ("65535", 65535)] {
            assert_eq!(
                destination(port, Profile::LoopbackOnly),
                Some(SocketAddr::from((Ipv4Addr::LOCALHOST, expected)))
            );
            assert!(destination(port, Profile::Direct).is_none());
        }
        for invalid in [
            "",
            "0",
            "09987",
            "+9987",
            "-1",
            "65536",
            " 9987",
            "9987 ",
            "９９８７",
            "localhost:9987",
            "127.0.0.1:9987",
            "192.0.2.2:9987",
            "[::1]:9987",
        ] {
            assert!(destination(invalid, Profile::LoopbackOnly).is_none());
        }

        let peer = destination("9987", Profile::LoopbackOnly).unwrap();
        let resolver = ExactPeer(peer);
        let original = peer.to_string();
        let matching = resolver.resolve(&original, None).await.unwrap();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].addr, original);
        assert_eq!(original, "127.0.0.1:9987");
        for other in [
            "9987",
            "localhost:9987",
            "127.0.0.1:9988",
            "127.0.0.2:9987",
            "192.0.2.2:9987",
            "[::1]:9987",
        ] {
            assert!(resolver.resolve(other, None).await.is_err());
        }
    }

    #[tokio::test]
    async fn only_selected_numeric_peer() {
        let target = destination("192.0.2.2:9987", Profile::Direct).unwrap();
        let resolver = ExactPeer(target);
        assert!(resolver.resolve("192.0.2.2:9988", None).await.is_err());
        assert_eq!(
            resolver
                .resolve(&target.to_string(), None)
                .await
                .unwrap()
                .len(),
            1
        );
        for addr in [
            "localhost:9987",
            "127.0.0.1:9987",
            "192.0.2.2:0",
            "0.0.0.0:9987",
        ] {
            assert!(destination(addr, Profile::Direct).is_none());
        }
    }
    #[test]
    fn refuse_empty_or_multiline_credentials() {
        assert!(read(&b"192.0.2.2:9987\n"[..]).is_none());
        assert!(read(&b"192.0.2.2:9987\none\ntwo"[..]).is_none());
    }
}
