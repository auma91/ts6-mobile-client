use std::{
    convert::Infallible,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::{NonZeroU16, NonZeroU64},
    task::Poll,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use ts6_connection_probe::direct::{valid_answer, Config, Direct, Error};
use ts6_peer_proof::ActiveSetup;
use ts6_session::transport::{
    resolver::{Answer, DnsError, PlatformDns, Query, Resolver, ServerAddress, MAX_ANSWERS},
    Attempt, SETUP_TIMEOUT_MS,
};

use super::Monotonic;

// The shared parser allows up to 254 host bytes, a colon and five port digits.
const MAX_ADDRESS_BYTES: usize = 260;
const MAX_INPUT_BYTES: usize = MAX_ADDRESS_BYTES + 2; // Optional CRLF.

enum Check {
    NumericPreview,
    NeedsPlatformDns,
    InvalidAddress,
    UnsafeAddress,
    InputFailed,
    PreviewFailed,
}

impl Check {
    fn report(self) -> (u8, &'static str) {
        match self {
            Self::NumericPreview => (0, "Valid numeric address. Local resolver preview ready."),
            Self::NeedsPlatformDns => (6, "Valid server name. Platform DNS required."),
            Self::InvalidAddress => (2, "Invalid address. Enter one host with an explicit port."),
            Self::UnsafeAddress => (7, "Unsafe address. Unspecified, broadcast or multicast."),
            Self::InputFailed => (1, "Address input could not be read."),
            Self::PreviewFailed => (1, "Local resolver preview failed."),
        }
    }
}

pub(super) fn run(input: impl Read, mut output: impl Write) -> u8 {
    let (code, message) = check(input).report();
    match writeln!(
        output,
        "{message} No DNS or sockets used. No trust established. No login. Connection gated pending approval."
    ) {
        Ok(()) => code,
        Err(_) => 1,
    }
}

// Windows PowerShell can preface a redirected UTF-8 pipe with a BOM.
// Allow exactly one at byte zero without relaxing the payload ceiling.
fn read_pipe(mut input: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(limit + 1);
    input.by_ref().take(3).read_to_end(&mut bytes)?;
    if bytes == b"\xef\xbb\xbf" {
        bytes.clear();
    }
    input
        .take((limit + 1 - bytes.len()) as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn check(input: impl Read) -> Check {
    let Ok(bytes) = read_pipe(input, MAX_INPUT_BYTES) else {
        return Check::InputFailed;
    };
    if bytes.len() > MAX_INPUT_BYTES {
        return Check::InvalidAddress;
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Check::InvalidAddress;
    };
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if text.len() > MAX_ADDRESS_BYTES {
        return Check::InvalidAddress;
    }
    let Some((host, port)) = text.rsplit_once(':') else {
        return Check::InvalidAddress;
    };
    let ip = numeric_host(host);
    let address = match text.parse::<ServerAddress>() {
        Ok(address) => address,
        // The parser uses the same error for unsafe literals and bad syntax.
        Err(_) if ip.is_some_and(unsafe_ip) && parse_port(port).is_some() => {
            return Check::UnsafeAddress
        }
        Err(_) => return Check::InvalidAddress,
    };
    let Some(port) = address.explicit_port() else {
        return Check::InvalidAddress;
    };
    match ip {
        Some(ip) => {
            let expected = SocketAddr::new(ip, port.get());
            match preview(address) {
                Some(actual) if actual == expected => Check::NumericPreview,
                _ => Check::PreviewFailed,
            }
        }
        None => Check::NeedsPlatformDns,
    }
}

fn numeric_host(host: &str) -> Option<IpAddr> {
    if let Some(ip) = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    {
        return ip.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    host.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
}

fn parse_port(port: &str) -> Option<NonZeroU16> {
    if port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    port.parse().ok()
}

fn unsafe_ip(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_unspecified() || ip.is_multicast() || ip == Ipv4Addr::BROADCAST
}

// One port line, at most 16 typed IP lines and a final dot line. Never
// preview a valid prefix if a later record is unsafe or the pipe was cut.
const MAX_REPLY: usize = 6 + MAX_ANSWERS * (3 + 45 + 1) + 2;

pub(super) fn preview_answers(input: impl Read) -> Option<SocketAddr> {
    let expected = select_answer(input)?;
    preview(expected.to_string().parse().ok()?).filter(|actual| *actual == expected)
}

fn select_answer(input: impl Read) -> Option<SocketAddr> {
    let bytes = read_pipe(input, MAX_REPLY).ok()?;
    let reply = std::str::from_utf8(&bytes).ok()?;
    if reply.len() > MAX_REPLY {
        return None;
    }
    let (port, records) = reply.strip_suffix("\n.\n")?.split_once('\n')?;
    let port = parse_port(port)?;
    let mut first = None;
    for (index, line) in records.split('\n').enumerate() {
        if index >= MAX_ANSWERS {
            return None;
        }
        let ip = match line.split_once(' ')? {
            ("1", ip) => IpAddr::V4(ip.parse().ok()?),
            ("28", ip) => IpAddr::V6(ip.parse().ok()?),
            _ => return None,
        };
        if !valid_answer(ip) {
            return None;
        }
        first.get_or_insert(ip);
    }
    Some(SocketAddr::new(first?, port.get()))
}

// The foreground owner has already checked the name and all record owners.
// A numeric result supplies neither approval nor an authenticated build.
// No caller-controlled metadata, stock credentials or fixture fallbacks.
pub(super) fn prepare(input: impl Read, mut output: impl Write) -> u8 {
    let Some(endpoint) = select_answer(input) else {
        return 1;
    };
    let endpoint = SocketAddr::new(endpoint.ip().to_canonical(), endpoint.port());
    let clock = Monotonic(Instant::now());
    let Ok(preview) = Direct::preview(ATTEMPT, endpoint, clock, SETUP_TIMEOUT_MS) else {
        return 1;
    };
    if preview.endpoint() != endpoint {
        return 1;
    }
    let config = Config {
        build: None,
        trust: None,
        active: &|| {
            Some(ActiveSetup {
                attempt: ATTEMPT,
                endpoint,
                unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs(),
            })
        },
        authorize_build: &|_| false,
        approve: &|_, _| false,
        entropy: &|| None,
    };
    if !matches!(preview.begin(config), Err(Error::MissingBuild)) {
        return 1;
    }
    match writeln!(
        output,
        "Direct route resolved. Authorized host build required. No server traffic or login."
    ) {
        Ok(()) => 8,
        Err(_) => 1,
    }
}

struct NoDns;

impl PlatformDns for NoDns {
    type Handle = Infallible;

    fn start(&mut self, _: &Query) -> Result<Self::Handle, DnsError> {
        Err(DnsError)
    }

    fn poll(&mut self, handle: &mut Self::Handle) -> Poll<(Query, Answer)> {
        match *handle {}
    }

    fn draw(&mut self, _: u32) -> u32 {
        0
    }
}

// Each invocation runs exactly one isolated preview.
const ATTEMPT: Attempt = Attempt {
    server: NonZeroU64::MIN,
    epoch: NonZeroU64::MIN,
};

fn preview(address: ServerAddress) -> Option<SocketAddr> {
    let mut resolver = Resolver::from_address(
        ATTEMPT.server,
        address,
        NoDns,
        Monotonic(Instant::now()),
        SETUP_TIMEOUT_MS,
    );
    let mut resolution = resolver.resolve(ATTEMPT, SETUP_TIMEOUT_MS).ok()?;
    match resolver.poll_resolution(&mut resolution) {
        Poll::Ready(Ok((ATTEMPT, endpoint))) => Some(endpoint),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{preview_answers, run, MAX_ANSWERS, MAX_INPUT_BYTES, MAX_REPLY};
    use std::io::{self, Cursor, Read};

    #[test]
    fn direct_opening_reports_only_the_missing_host_build() {
        for batch in [
            "9987\n1 192.0.2.19\n.\n",
            "9987\n28 ::ffff:192.0.2.19\n.\n",
            "54001\n28 2001:db8::10\n1 192.0.2.19\n.\n",
        ] {
            let mut output = Vec::new();
            assert_eq!(super::prepare(batch.as_bytes(), &mut output), 8);
            assert_eq!(output, b"Direct route resolved. Authorized host build required. No server traffic or login.\n");
        }
    }

    #[test]
    fn unscoped_link_local_invalidates_the_entire_batch_in_either_order() {
        for batch in [
            "9987\n1 192.0.2.19\n28 fe80::1\n.\n",
            "9987\n28 fe80::1\n1 192.0.2.19\n.\n",
        ] {
            assert!(preview_answers(batch.as_bytes()).is_none());
            let mut output = Vec::new();
            assert_eq!(super::prepare(batch.as_bytes(), &mut output), 1);
            assert!(output.is_empty());
        }
    }

    #[test]
    fn direct_opening_rejects_unfinished_or_unsafe_batches_silently() {
        for batch in [
            "9987\n1 192.0.2.19\n",
            "0\n1 192.0.2.19\n.\n",
            "9987\n1 192.0.2.19\n28 ff02::1\n.\n",
            "9987\n1 192.0.2.19\n.\ntrailing",
            "unknown.example:9987",
        ] {
            let mut output = Vec::new();
            assert_eq!(super::prepare(batch.as_bytes(), &mut output), 1);
            assert!(output.is_empty());
        }
    }

    fn assert_report(input: impl Read, expected_code: u8, expected_message: &str) {
        let mut output = Vec::new();
        assert_eq!(run(input, &mut output), expected_code);
        assert_eq!(
            output,
            format!("{expected_message} No DNS or sockets used. No trust established. No login. Connection gated pending approval.\n").as_bytes()
        );
    }

    #[test]
    fn both_offline_child_pipes_accept_one_leading_utf8_preamble() {
        assert_report(
            "\u{feff}voice.example:9987".as_bytes(),
            6,
            "Valid server name. Platform DNS required.",
        );
        let batch = "\u{feff}9987\n1 192.0.2.1\n.\n";
        assert_eq!(
            preview_answers(batch.as_bytes()),
            Some("192.0.2.1:9987".parse().unwrap())
        );
        for prefix in ["\u{feff}\u{feff}", " \u{feff}"] {
            assert!(
                preview_answers(format!("{prefix}9987\n1 192.0.2.1\n.\n").as_bytes()).is_none()
            );
            assert_report(
                format!("{prefix}voice.example:9987").as_bytes(),
                2,
                "Invalid address. Enter one host with an explicit port.",
            );
        }
    }

    #[test]
    fn answer_preview_keeps_first_ip_and_original_port() {
        for (batch, expected) in [
            (
                "43210\n28 2001:db8::1\n1 192.0.2.2\n.\n",
                "[2001:db8::1]:43210",
            ),
            ("00001\n1 192.0.2.1\n28 2001:db8::2\n.\n", "192.0.2.1:1"),
        ] {
            assert_eq!(
                preview_answers(batch.as_bytes()),
                Some(expected.parse().unwrap())
            );
        }
    }

    #[test]
    fn answer_preview_rejects_mixed_unsafe_or_incomplete_sets() {
        for bad in [
            "",
            "1\n.\n",
            "0\n1 192.0.2.2\n.\n",
            "65536\n1 192.0.2.2\n.\n",
            "9987\n1 192.0.2.2\n",
            "9987\n1 192.0.2.2\n.\nextra",
            "9987\n1 ::1\n.\n",
            "9987\n28 192.0.2.2\n.\n",
            "9987\n1 host.example\n.\n",
            "9987\n1 192.0.2.2\n5 alias.example\n.\n",
            "9987\n1 192.0.2.2\n28 ::ffff:224.0.0.1\n.\n",
            "9987\n28 ::\n1 192.0.2.2\n.\n",
            "9987\n28 2001:db8::1\n1 255.255.255.255\n.\n",
        ] {
            assert!(preview_answers(bad.as_bytes()).is_none());
        }
        for count in [MAX_ANSWERS, MAX_ANSWERS + 1] {
            let batch = format!("65535\n{}.\n", "1 192.0.2.1\n".repeat(count));
            assert_eq!(
                preview_answers(batch.as_bytes()).is_some(),
                count == MAX_ANSWERS
            );
        }
        let mut long = Cursor::new([b'x'; MAX_REPLY + 12]);
        assert!(preview_answers(&mut long).is_none());
        assert_eq!(long.position(), MAX_REPLY as u64 + 1);
    }

    #[test]
    fn fixed_reports_for_literals_and_names() {
        for input in [
            "192.0.2.40:9987",
            "[2001:db8::40]:65535\n",
            "[::ffff:192.0.2.40]:00001\r\n",
        ] {
            assert_report(
                input.as_bytes(),
                0,
                "Valid numeric address. Local resolver preview ready.",
            );
        }
        assert_report(
            b"marker.example.:9987\n".as_slice(),
            6,
            "Valid server name. Platform DNS required.",
        );
    }

    #[test]
    fn invalid_input_report_redacts_all_input() {
        for input in [
            b"".as_slice(),
            b"marker.example",
            b"[2001:db8::40]",
            b"2001:db8::40:9987",
            b"127.1:9987",
            b"marker.example:",
            b"marker.example:0",
            b"marker.example:65536",
            b"marker.example:+80",
            b" ts.example:9987",
            b"ts.example:9987\n\n",
            b"ts.example:9987\r",
            b"ts.example:9987\nsecond.example:9987\n",
            b"ts.example:9987\0",
            b"ts.example\xff:9987",
            b"ts3://ts.example:9987",
            b"marker:sentinel@ts.example:9987",
            b"ts.example:9987?pin=sentinel",
            b"255.255.255.255:0",
            b"[ff02::1%1]:9987",
        ] {
            assert_report(
                input,
                2,
                "Invalid address. Enter one host with an explicit port.",
            );
        }
    }

    #[test]
    fn unsafe_literal_reports_are_distinct_and_redacted() {
        for input in [
            "0.0.0.0:9987",
            "255.255.255.255:9987",
            "224.0.0.1:9987",
            "[::]:9987",
            "[ff02::1]:9987",
            "[::ffff:0.0.0.0]:9987",
            "[::ffff:255.255.255.255]:9987",
            "[::ffff:224.0.0.1]:9987",
        ] {
            assert_report(
                input.as_bytes(),
                7,
                "Unsafe address. Unspecified, broadcast or multicast.",
            );
        }
    }

    #[test]
    fn bounds_reads_and_redacts_io_errors() {
        let mut long_input = Cursor::new([b'x'; MAX_INPUT_BYTES + 16]);
        assert_report(
            &mut long_input,
            2,
            "Invalid address. Enter one host with an explicit port.",
        );
        assert_eq!(long_input.position(), (MAX_INPUT_BYTES + 1) as u64);

        struct BrokenInput;
        impl Read for BrokenInput {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("synthetic detail"))
            }
        }
        assert_report(BrokenInput, 1, "Address input could not be read.");
    }
}
