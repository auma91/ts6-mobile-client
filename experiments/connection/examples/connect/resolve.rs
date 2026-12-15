//! One direct host query. The session resolver's name path always tries SRV,
//! so only pass its numeric path the first validated address and original port.
use super::{address_check, Monotonic};
use address_check::{InputError, ATTEMPT};
use std::{
    io::{Read, Write},
    net::SocketAddr,
    task::Poll,
    thread,
    time::{Duration, Instant},
};
use ts6_session::{
    ports::Clock,
    transport::resolver::{
        Answer, DnsError, Lookup, PlatformDns, Query, ServerAddress, MAX_ANSWERS,
    },
};

#[cfg(any(windows, test))]
#[path = "windows_dns.rs"]
mod windows_dns;

#[cfg(windows)]
use windows_dns::prepare;

#[cfg(not(windows))]
fn prepare() -> Result<address_check::NoDns, DnsError> {
    Err(DnsError)
}

const TIMEOUT_MS: u64 = 5_000;

enum Error {
    Input,
    Invalid,
    Failed,
    Timeout,
}

pub(super) fn run(input: impl Read, output: impl Write) -> u8 {
    report(resolve(input, prepare, Monotonic(Instant::now())), output)
}

fn report(result: Result<SocketAddr, Error>, mut output: impl Write) -> u8 {
    let (code, message) = match result {
        Ok(_) => (0, "Numeric preview ready."),
        Err(Error::Input) => (1, "Address input could not be read."),
        Err(Error::Invalid) => (2, "Enter a qualified server name with an explicit port."),
        Err(Error::Failed) => (1, "Platform DNS unavailable or lookup failed."),
        Err(Error::Timeout) => (4, "Platform DNS timed out."),
    };
    match writeln!(
        output,
        "{message} No server connection. No trust established. No login."
    ) {
        Ok(()) => code,
        Err(_) => 1,
    }
}

fn resolve<D: PlatformDns>(
    input: impl Read,
    prepare: impl FnOnce() -> Result<D, DnsError>,
    clock: impl Clock + Copy,
) -> Result<SocketAddr, Error> {
    let text = address_check::read_address(input).map_err(|e| match e {
        InputError::Invalid => Error::Invalid,
        InputError::Read => Error::Input,
    })?;
    let address = text.parse::<ServerAddress>().map_err(|_| Error::Invalid)?;
    let port = address.explicit_port().ok_or(Error::Invalid)?;
    let (host, _) = text.rsplit_once(':').ok_or(Error::Invalid)?;
    let host = host.strip_suffix('.').unwrap_or(host);
    if !host.contains('.') || address_check::numeric_host(host).is_some() {
        return Err(Error::Invalid);
    }
    let query = Query {
        attempt: ATTEMPT,
        lookup: Lookup::Host(host.to_owned()),
    };

    let deadline = clock.now_ms().saturating_add(TIMEOUT_MS);
    let remaining = || {
        let now = clock.now_ms();
        if now >= deadline {
            return Err(Error::Timeout);
        }
        Ok(deadline - now)
    };
    let provider = prepare();
    remaining()?;
    let mut dns = provider.map_err(|_| Error::Failed)?;
    let started = dns.start(&query);
    remaining()?;
    let mut handle = started.map_err(|_| Error::Failed)?;
    let (tag, answer) = loop {
        remaining()?;
        match dns.poll(&mut handle) {
            Poll::Ready(result) if result.0.attempt == ATTEMPT => break result,
            _ => thread::sleep(Duration::from_millis(remaining()?.min(2))),
        }
    };
    drop(handle);
    remaining()?;
    let Answer::Addresses(ips) = answer else {
        return Err(Error::Failed);
    };
    if tag != query || ips.len() > MAX_ANSWERS || ips.iter().copied().any(address_check::unsafe_ip)
    {
        return Err(Error::Failed);
    }
    let expected = SocketAddr::new(*ips.first().ok_or(Error::Failed)?, port.get());
    let literal = expected.to_string().parse().map_err(|_| Error::Failed)?;
    let preview = address_check::preview(literal, clock, deadline);
    remaining()?;
    preview
        .filter(|endpoint| *endpoint == expected)
        .ok_or(Error::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, io::Cursor, net::Ipv4Addr, num::NonZeroU64};

    #[derive(Default)]
    struct Lab {
        now: Cell<u64>,
        live: Cell<bool>,
        expire_on_release: bool,
    }

    impl Clock for &Lab {
        fn now_ms(&self) -> u64 {
            self.now.get()
        }
    }

    struct Handle<'a>(&'a Lab);

    impl Drop for Handle<'_> {
        fn drop(&mut self) {
            assert!(self.0.live.replace(false));
            if self.0.expire_on_release {
                self.0.now.set(TIMEOUT_MS);
            }
        }
    }

    struct Fake<'a> {
        lab: &'a Lab,
        reply: Option<Answer>,
        stale: bool,
        wrong_host: bool,
    }

    impl<'a> PlatformDns for Fake<'a> {
        type Handle = Handle<'a>;

        fn start(&mut self, query: &Query) -> Result<Self::Handle, DnsError> {
            assert!(query.attempt == ATTEMPT);
            assert!(query.lookup == Lookup::Host("Voice.example".into()));
            assert!(!self.lab.live.replace(true));
            Ok(Handle(self.lab))
        }

        fn poll(&mut self, _: &mut Self::Handle) -> Poll<(Query, Answer)> {
            let mut tag = Query {
                attempt: ATTEMPT,
                lookup: Lookup::Host("Voice.example".into()),
            };
            if std::mem::take(&mut self.stale) {
                tag.attempt.epoch = NonZeroU64::MAX;
                return Poll::Ready((tag, Answer::Failed));
            }
            if self.wrong_host {
                tag.lookup = Lookup::Host("alias.example".into());
            }
            match self.reply.take() {
                Some(answer) => Poll::Ready((tag, answer)),
                None => {
                    self.lab.now.set(TIMEOUT_MS);
                    Poll::Pending
                }
            }
        }

        fn draw(&mut self, _: u32) -> u32 {
            panic!("unexpected SRV selection")
        }
    }

    fn simulate(reply: Option<Answer>, stale: bool, wrong_host: bool) -> Result<SocketAddr, Error> {
        let lab = Lab::default();
        let fake = Fake {
            lab: &lab,
            reply,
            stale,
            wrong_host,
        };
        let result = resolve(b"Voice.example.:43210\r\n".as_slice(), || Ok(fake), &lab);
        assert!(!lab.live.get());
        result
    }

    #[test]
    fn skips_stale_completion_preserves_first_ip_and_explicit_port_then_redacts() {
        let ips = vec!["2001:db8::1".parse().unwrap(), Ipv4Addr::LOCALHOST.into()];
        let result = simulate(Some(Answer::Addresses(ips)), true, false);
        assert!(matches!(result, Ok(addr) if addr == "[2001:db8::1]:43210".parse().unwrap()));
        let mut out = Vec::new();
        assert_eq!(report(result, &mut out), 0);
        assert_eq!(
            out,
            b"Numeric preview ready. No server connection. No trust established. No login.\n"
        );
    }

    #[test]
    fn fails_closed_and_releases_on_failure_or_timeout() {
        let ip = Ipv4Addr::LOCALHOST.into();
        for answer in [
            Answer::Failed,
            Answer::Absent,
            Answer::Srv(vec![]),
            Answer::Addresses(vec![]),
            Answer::Addresses(vec![ip; MAX_ANSWERS + 1]),
            Answer::Addresses(vec![ip, "::ffff:224.0.0.1".parse().unwrap()]),
        ] {
            assert!(matches!(
                simulate(Some(answer), false, false),
                Err(Error::Failed)
            ));
        }
        let answer = Answer::Addresses(vec![ip]);
        assert!(matches!(
            simulate(Some(answer), false, true),
            Err(Error::Failed)
        ));
        assert!(matches!(simulate(None, false, false), Err(Error::Timeout)));
    }

    #[test]
    fn setup_and_handle_release_share_the_deadline() {
        let input = b"Voice.example:9987".as_slice();
        let lab = Lab {
            expire_on_release: true,
            ..Lab::default()
        };
        let prepare = || {
            Ok(Fake {
                lab: &lab,
                reply: Some(Answer::Addresses(vec![Ipv4Addr::LOCALHOST.into()])),
                stale: false,
                wrong_host: false,
            })
        };
        assert!(matches!(resolve(input, prepare, &lab), Err(Error::Timeout)));
        assert!(!lab.live.get());
        let late = || {
            lab.now.set(TIMEOUT_MS * 2);
            Ok(address_check::NoDns)
        };
        assert!(matches!(resolve(input, late, &lab), Err(Error::Timeout)));
        let unavailable = || Err::<address_check::NoDns, _>(DnsError);
        assert!(matches!(
            resolve(input, unavailable, &lab),
            Err(Error::Failed)
        ));
    }

    #[test]
    fn rejects_invalid_input_before_platform_preparation() {
        let never = || -> Result<address_check::NoDns, DnsError> { panic!("unexpected lookup") };
        for text in [
            "192.0.2.2:80",
            "[::ffff:192.0.2.2]:80",
            "127.1:1",
            "alias:1",
            "alias.:1",
            "a.b",
            "a.b:0",
            "a.b:65536",
            "a.b:1\nx",
            "user@a.b:1",
            "a.b:1?token=x",
        ] {
            assert!(matches!(
                resolve(text.as_bytes(), never, &Lab::default()),
                Err(Error::Invalid)
            ));
        }
        let mut long = Cursor::new([b'x'; 512]);
        assert!(matches!(
            resolve(&mut long, never, &Lab::default()),
            Err(Error::Invalid)
        ));
        assert_eq!(long.position(), 263);
    }
}
