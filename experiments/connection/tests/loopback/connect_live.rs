use super::{drive, packet, receipt, receive, send};
use crate::support::{
    challenge, cookie, frames_with_window, omega, point, valid_ack_with, LICENSE_EPOCH, PIN_SEED,
};
use std::{
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    num::NonZeroU32,
    process::{Child, Command, Stdio},
    task::Poll,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const OPENING_KEY: &[u8; 16] = br"c:\windows\syste";
const OPENING_NONCE: &[u8; 16] = br"m\firewall32.cpl";

#[test]
#[ignore = "coordinator only: spawns connect-live with an IPv4 loopback fixture"]
fn local_clientek_sends_disposable_proof_then_exits() {
    let revision = option_env!("TS6_LOCAL_BUILD_EPOCH").map(|epoch| {
        let revision = epoch
            .parse::<NonZeroU32>()
            .expect("compiled fixture revision must be a nonzero u32");
        assert!(
            revision.to_string() == epoch,
            "compiled fixture revision must use canonical decimal"
        );
        revision.get()
    });
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind fixture peer");
    server
        .set_nonblocking(true)
        .expect("set fixture nonblocking");
    let endpoint = server.local_addr().expect("fixture endpoint");
    // A supplied numeric revision alone must still be rejected in a default build.
    let input = batch(endpoint, revision.unwrap_or(81));
    let mut child = FixtureChild::spawn(&input);
    let Some(revision) = revision else {
        assert_eq!(child.wait_for_stop(), (9, Diagnostic::MissingBuild));
        assert_quiet(&server);
        return;
    };

    let (hello, peer) = first_hello(&server, &mut child).unwrap_or_else(|(code, reason)| {
        panic!("connect-live exited before hello with code {code} ({reason:?})")
    });
    assert_eq!(peer.ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(hello.len(), 34);
    assert!(hello.starts_with(b"TS3INIT1\0\x65\0\0\x08"));
    assert!(hello[13..17] == revision.to_be_bytes() && hello[17] == 0);
    let answer = cookie(hello[22..26].try_into().expect("fixture nonce length"));
    send(&server, peer, &answer);

    let echo = drive(|| packet(&server, peer));
    assert!(echo.starts_with(b"TS3INIT1\0\x65\0\0\x08"));
    assert!(echo.get(17) == Some(&2) && echo.get(18..) == Some(&answer[12..]));
    let puzzle = challenge();
    send(&server, peer, &puzzle);
    let step4 = drive(|| packet(&server, peer));
    assert!(step4.get(18..250) == Some(&puzzle[12..]));

    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("fixture wall clock")
        .as_secs()
        .checked_sub(LICENSE_EPOCH)
        .and_then(|offset| u32::try_from(offset).ok())
        .expect("fixture license time fits wire offsets");
    let expires = seconds.checked_add(60).expect("fixture license expiry");
    let frames = frames_with_window(
        0,
        OPENING_KEY,
        OPENING_NONCE,
        seconds.saturating_sub(60)..expires,
    );
    for (id, frame) in (0u16..).zip(&frames) {
        send(&server, peer, frame);
        let ack = drive(|| packet(&server, peer));
        assert!(
            valid_ack_with(&ack, id, id, 0, OPENING_KEY, OPENING_NONCE),
            "opening fragment ACK"
        );
    }

    let proof = drive(|| packet(&server, peer));
    // Verify against the original step 4. Discard the helper's fixed-window
    // fixture ACK and keep the peer silent after clientek.
    let _ = receipt::receipt(&step4, &proof, OPENING_KEY, OPENING_NONCE);
    assert_eq!(child.wait_for_stop(), (19, Diagnostic::ProofSent));
    assert_quiet(&server);
}

fn first_hello(
    server: &UdpSocket,
    child: &mut FixtureChild,
) -> Result<(Vec<u8>, SocketAddr), (i32, Diagnostic)> {
    drive(|| match receive(server) {
        Poll::Ready(hello) => Poll::Ready(Ok(hello)),
        Poll::Pending => child
            .try_stop()
            .map_or(Poll::Pending, |stop| Poll::Ready(Err(stop))),
    })
}

fn assert_quiet(server: &UdpSocket) {
    server.set_nonblocking(false).expect("set fixture blocking");
    server
        .set_read_timeout(Some(Duration::from_millis(150)))
        .expect("set fixture quiet window");
    assert!(
        matches!(
            server.recv_from(&mut [0; 600]),
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
        ),
        "unexpected datagram after connect-live stopped"
    );
}

fn batch(endpoint: SocketAddr, revision: u32) -> String {
    let hex = |bytes: &[u8]| {
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    format!(
        "{}\n1 127.0.0.1\n.\nts6-profile-v1\nendpoint={endpoint}\nos=Windows\n\
         revision={revision}\npin={}\nauthorized_root={}\n",
        endpoint.port(),
        hex(&omega(PIN_SEED)),
        hex(&point(7)),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Diagnostic {
    MissingBuild,
    ProfileBuildRejected,
    SocketSetupFailed,
    ProofSent,
    UnrecognizedOutput,
}

struct FixtureChild {
    process: Child,
}

impl FixtureChild {
    fn spawn(input: &str) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_connect-live"));
        command
            .arg("--local-clientek")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Winsock needs SystemRoot even in the isolated fixture process.
        command.env(
            "SystemRoot",
            std::env::var_os("SystemRoot").expect("Windows SystemRoot"),
        );
        let mut child = Self {
            process: command.spawn().expect("spawn connect-live"),
        };
        child
            .process
            .stdin
            .take()
            .expect("fixture stdin")
            .write_all(input.as_bytes())
            .expect("write fixture batch");
        child
    }

    fn try_stop(&mut self) -> Option<(i32, Diagnostic)> {
        let status = self.process.try_wait().expect("poll connect-live exit")?;
        let code = status.code().expect("Windows exit code");
        let mut stdout = self.process.stdout.take().expect("fixture stdout");
        if stdout.read(&mut [0]).expect("read fixture stdout") != 0 {
            return Some((code, Diagnostic::UnrecognizedOutput));
        }
        let mut stderr = Vec::new();
        self.process
            .stderr
            .take()
            .expect("fixture stderr")
            .take(256)
            .read_to_end(&mut stderr)
            .expect("read fixture stderr");

        // Classify only exact, fixed output. Child output never enters a failure message.
        let diagnostic = match stderr.as_slice() {
            b"Windows profile rejected (Missing(Revision)). No opening sent.\n" => {
                Diagnostic::MissingBuild
            }
            b"Windows profile rejected (Build). No opening sent.\n" => {
                Diagnostic::ProfileBuildRejected
            }
            b"Disposable clientek stopped (Configuration(Transport(Lost))). No login.\n" => {
                Diagnostic::SocketSetupFailed
            }
            b"Disposable clientek sent. Fresh peer proof required. No login.\n" => {
                Diagnostic::ProofSent
            }
            _ => Diagnostic::UnrecognizedOutput,
        };
        Some((code, diagnostic))
    }

    fn wait_for_stop(&mut self) -> (i32, Diagnostic) {
        drive(|| self.try_stop().map_or(Poll::Pending, Poll::Ready))
    }
}

impl Drop for FixtureChild {
    fn drop(&mut self) {
        if matches!(self.process.try_wait(), Ok(Some(_))) {
            return;
        }
        // Only the failure path needs termination. Never block during unwinding.
        if self.process.kill().is_err() {
            eprintln!("Could not terminate the loopback child");
            return;
        }
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            match self.process.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        eprintln!("Loopback child exit was not confirmed");
    }
}
