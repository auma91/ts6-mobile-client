//! Shared disposable SDK connection stages for private compatibility checks.
//! Callers own destination approval, deadlines and SDK disconnect on every
//! outcome. The SDK uses its normal handshake checks and default identity
//! metadata. This path has no independent pre-credential pin.

use std::{
    net::{Ipv4Addr, SocketAddr},
    num::{NonZeroU16, NonZeroU64},
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::time::timeout;
use ts6_connection_probe::direct::valid_answer;
use tsclient_rs::{
    AbortSignal, AddrResolver, Client, ClientOptions, ClientStatus, ClientUpdateProperties, Error,
    Event, Patch, ResolvedAddr, ViewStatus, generate_identity,
};
use zeroize::Zeroizing;

/// Sanitized progress for callers that need to report it.
pub enum Milestone {
    Connecting,
    Login { major: u8 },
    Welcome,
    MuteUpdate,
    MuteSeen { update_event: bool },
}

// No SRV, nickname search, TSDNS, redirect or second candidate.
struct ExactPeer(String);

#[async_trait::async_trait]
impl AddrResolver for ExactPeer {
    async fn resolve(
        &self,
        addr: &str,
        _: Option<&AbortSignal>,
    ) -> Result<Vec<ResolvedAddr>, Error> {
        if addr != self.0.as_str() {
            return Err(Error::NotConnected);
        }
        Ok(vec![ResolvedAddr {
            addr: self.0.clone(),
            source: "direct".into(),
            expiry: Instant::now() + Duration::from_secs(15),
        }])
    }
}

pub fn describe(e: Error) -> &'static str {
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

fn allowed_peer(peer: SocketAddr) -> bool {
    peer.port() != 0
        && (peer.ip() == Ipv4Addr::LOCALHOST
            || (cfg!(windows)
                && peer.is_ipv4()
                && !peer.ip().is_loopback()
                && valid_answer(peer.ip())))
}

const EMULATOR_HOST_ENABLED: bool = cfg!(all(
    feature = "local-ffi",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions,
));

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalRoute {
    Loopback,
    EmulatorHost,
}

impl LocalRoute {
    pub(crate) const FFI: Self = if EMULATOR_HOST_ENABLED {
        Self::EmulatorHost
    } else {
        Self::Loopback
    };

    fn ip(self) -> Ipv4Addr {
        match self {
            Self::Loopback => Ipv4Addr::LOCALHOST,
            Self::EmulatorHost => Ipv4Addr::new(10, 0, 2, 2),
        }
    }

    pub(crate) fn endpoint(self, port: NonZeroU16) -> SocketAddr {
        SocketAddr::from((self.ip(), port.get()))
    }

    pub(crate) fn allows(self, peer: SocketAddr) -> bool {
        (self == Self::Loopback || self == Self::FFI) && peer.ip() == self.ip() && peer.port() != 0
    }
}

/// Apply the private compatibility password bounds.
pub fn valid_password(secret: &str) -> bool {
    !secret.is_empty() && secret.len() <= 1024 && !secret.chars().any(char::is_control)
}

/// Create a fresh SDK client, local handle and mute observer without dialing.
/// Android accepts only 127.0.0.1. Windows also accepts the CLI's direct IPv4
/// profile. The caller supplies an approved peer and a private, disposable password.
pub fn disposable(
    peer: SocketAddr,
    secret: Zeroizing<String>,
) -> Option<(Client, NonZeroU64, Mute)> {
    if !allowed_peer(peer) {
        return None;
    }
    disposable_at(peer, secret)
}

pub(crate) fn disposable_local(
    route: LocalRoute,
    peer: SocketAddr,
    secret: Zeroizing<String>,
) -> Option<(Client, NonZeroU64, Mute)> {
    if !route.allows(peer) {
        return None;
    }
    disposable_at(peer, secret)
}

fn disposable_at(
    peer: SocketAddr,
    mut secret: Zeroizing<String>,
) -> Option<(Client, NonZeroU64, Mute)> {
    if !valid_password(&secret) {
        return None;
    }
    let mut bytes = [0u8; 11];
    getrandom::getrandom(&mut bytes).ok()?;
    let handle = NonZeroU64::new(u64::from_be_bytes(bytes[3..].try_into().ok()?))?;
    let nick = format!("Rust-Test-{:02x}{:02x}{:02x}", bytes[0], bytes[1], bytes[2]);
    // The SDK may fall back to the original destination after resolution.
    let address = peer.to_string();
    let opts = ClientOptions {
        resolver: Some(Box::new(ExactPeer(address.clone()))),
        reconnect: None,
        server_password: Some(std::mem::take(&mut *secret)),
        ..Default::default()
    };
    let client = Client::new(generate_identity(8), address, nick, opts);
    let mute = Mute::install(&client);
    Some((client, handle, mute))
}

/// Connect once using the SDK checks and wait for a live welcome view.
pub async fn welcome(
    client: &mut Client,
    mut report: impl FnMut(Milestone),
) -> Result<(), &'static str> {
    report(Milestone::Connecting);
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
    report(Milestone::Login { major });
    if caps.host_message_mode == 3 {
        return Err("host_quit");
    }
    client.wait_view_ready(None).await.map_err(describe)?;
    if client.view_status() != ViewStatus::Live {
        return Err("view");
    }
    report(Milestone::Welcome);
    Ok(())
}

/// Post-welcome mute verification for the SDK client returned with this observer.
pub struct Mute(Arc<AtomicI32>);

impl Mute {
    fn install(client: &Client) -> Self {
        let observer = Self(Arc::new(AtomicI32::new(0)));
        let seen = observer.0.clone();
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
        observer
    }

    /// Apply mute and disable hardware. Require an explicitly muted self row in
    /// the live room. The update callback is reported as diagnostic evidence.
    pub async fn observe(
        &self,
        client: &Client,
        me: i32,
        room: NonZeroU64,
        mut report: impl FnMut(Milestone),
    ) -> Result<(), &'static str> {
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
        report(Milestone::MuteUpdate);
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
                    report(Milestone::MuteSeen {
                        update_event: self.0.load(Ordering::Acquire) == -me,
                    });
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| "mute_timeout")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolver_returns_only_the_original_numeric_peer() {
        let loopback = "127.0.0.1:9987";
        let emulator = "10.0.2.2:9987";
        let direct = "192.0.2.2:9987";
        for (original, alternates) in [
            (loopback, [emulator, direct]),
            (emulator, [loopback, direct]),
            (direct, [loopback, emulator]),
        ] {
            let resolver = ExactPeer(original.to_owned());
            let matching = resolver.resolve(original, None).await.unwrap();
            assert_eq!(matching.len(), 1);
            assert_eq!(matching[0].addr, original);
            for other in alternates.into_iter().chain([
                "",
                "9987",
                "localhost:9987",
                "127.0.0.1:9988",
                "127.0.0.2:9987",
                "10.0.2.2:9988",
                "10.0.2.3:9987",
                "192.0.2.2:9988",
                "[::1]:9987",
            ]) {
                assert!(resolver.resolve(other, None).await.is_err());
            }
        }
    }

    #[test]
    fn local_routes_require_their_own_numeric_host_and_a_nonzero_port() {
        for (route, endpoint, enabled) in [
            (LocalRoute::Loopback, "127.0.0.1:9987", true),
            (
                LocalRoute::EmulatorHost,
                "10.0.2.2:9987",
                EMULATOR_HOST_ENABLED,
            ),
        ] {
            assert_eq!(
                route.endpoint(NonZeroU16::new(9987).unwrap()),
                endpoint.parse::<SocketAddr>().unwrap(),
            );
            for peer in [
                "127.0.0.1:9987",
                "10.0.2.2:9987",
                "127.0.0.1:0",
                "10.0.2.2:0",
                "127.0.0.2:9987",
                "10.0.2.3:9987",
                "192.0.2.2:9987",
                "[::ffff:10.0.2.2]:9987",
            ] {
                assert_eq!(
                    route.allows(peer.parse().unwrap()),
                    enabled && peer == endpoint,
                );
            }
        }
    }

    #[test]
    fn disposable_refuses_inputs_outside_the_existing_profiles() {
        for peer in [
            "127.0.0.1:0",
            "127.0.0.2:9987",
            "0.0.0.0:9987",
            "224.0.0.1:9987",
            "255.255.255.255:9987",
            "[::1]:9987",
            "[::ffff:127.0.0.1]:9987",
            #[cfg(target_os = "android")]
            "10.0.2.2:9987",
            #[cfg(target_os = "android")]
            "192.0.2.2:9987",
        ] {
            assert!(disposable(peer.parse().unwrap(), Zeroizing::new("fixture".into())).is_none());
        }
        let loopback = "127.0.0.1:9987".parse().unwrap();
        let oversized = "x".repeat(1025);
        for secret in ["", "one\ntwo", oversized.as_str()] {
            assert!(disposable(loopback, Zeroizing::new(secret.into())).is_none());
        }
        assert!(allowed_peer(loopback));
        assert_eq!(
            allowed_peer("192.0.2.2:9987".parse().unwrap()),
            cfg!(windows)
        );
    }
}
