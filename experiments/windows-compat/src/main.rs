#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Read},
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU64,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use ts6_connection_probe::direct::{Direct, parse_port};
use ts6_session::{ports::Clock, transport::Attempt};
use tsclient_rs::{AbortSignal, Client, ClientStatus, Error, Event, ViewStatus};
use windows_compat::connection::{self, Milestone, Mute, disposable};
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

mod channel;
mod discover;
mod lab;
mod state;
type Run = Result<(), &'static str>;

fn report(milestone: Milestone) {
    match milestone {
        Milestone::Connecting => println!("step=connect"),
        Milestone::Login { major } => println!("login=true major={major}"),
        Milestone::Welcome => println!("welcome=true"),
        Milestone::MuteUpdate => println!("mute_update=true"),
        Milestone::MuteSeen { update_event } => {
            println!("own_mute_seen=true update_event={update_event}")
        }
    }
}

async fn welcome(client: &mut Client) -> Run {
    connection::welcome(client, report).await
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
    if !connection::valid_password(secret) {
        return None;
    }
    Some((
        destination(address, profile)?,
        Zeroizing::new(secret.to_owned()),
    ))
}

async fn close(client: &mut Client) -> bool {
    matches!(
        timeout(Duration::from_secs(3), client.disconnect()).await,
        Ok(Ok(()))
    ) && client.status() == ClientStatus::Disconnected
}

enum Invocation {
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

    #[test]
    fn loopback_accepts_only_canonical_port_input() {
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
    }

    #[test]
    fn direct_accepts_only_canonical_non_loopback_ipv4() {
        let direct = "192.0.2.2:9987";
        assert_eq!(
            destination(direct, Profile::Direct),
            Some(direct.parse().unwrap())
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
