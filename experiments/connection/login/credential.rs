//! Normal server-password login for an already authenticated connection.

use super::{Current, Error, Login, Session};
use sha1::{Digest, Sha1};
use std::{cell::OnceCell, io::Read};
use ts6_command_frames::established::Port;
use ts6_session::transport::{
    client_init::{self, ClientInput, SetupBinding, TransformedServerPassword},
    init1::ClientBuild,
    Authentication,
};
use zeroize::Zeroizing;

const MAX_PASSWORD_BYTES: usize = 1024;
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Explicit client initialization fields for this setup, separate from the password.
pub struct ClientFields<'a> {
    pub nickname: &'a str,
    pub output_hardware: bool,
    pub default_channel: &'a str,
    pub metadata: &'a str,
    pub key_offset: u64,
    pub phonetic_nickname: &'a str,
}

/// Build the foreground password callback for [Login::start_with_server_password].
/// Bind the record to the original setup selected by the credential owner.
/// Never obtain the expected token from an arbitrary requesting login.
/// Supply the exact byte length of one complete, already available private
/// in-memory record. The caller owns the deadline, must ensure every read is
/// nonblocking, and must provide a reader whose EOF ends this record. The caller
/// is also responsible for clearing the source's own storage.
/// The callback requires EOF at the declared boundary and fails closed on any
/// read error or malformed input. It reads only when the login invokes it.
pub fn private_password_provider(
    expected: ts6_session::transport::SetupToken,
    mut record: impl Read,
    byte_len: usize,
) -> impl FnOnce(&Authentication) -> Option<Zeroizing<String>> {
    move |request| {
        if request.token() != expected || !(1..=MAX_PASSWORD_BYTES).contains(&byte_len) {
            return None;
        }

        // Reserve one extra byte to distinguish EOF from an oversized record.
        let mut scratch = Zeroizing::new([0; MAX_PASSWORD_BYTES + 1]);
        let mut filled = 0;
        loop {
            let count = record.read(&mut scratch[filled..=byte_len]).ok()?;
            if count == 0 {
                break;
            }
            if count > byte_len - filled {
                return None;
            }
            filled += count;
        }
        if filled != byte_len {
            return None;
        }

        let bytes = &scratch[..filled];
        if bytes.iter().any(|&byte| matches!(byte, 0 | b'\r' | b'\n')) {
            return None;
        }
        let password = std::str::from_utf8(bytes).ok()?;
        Some(Zeroizing::new(password.to_owned()))
    }
}

impl<P: Port, A: FnMut() -> Option<Current>> Login<P, A> {
    /// Start a password-bearing login under the same gates as [Self::start].
    /// The provider runs once at most, synchronously and only on an approved setup.
    /// Keep it bounded and pass an owned password of 1–1024 UTF-8 bytes. Return `None` on denial,
    /// withdrawal or uncertainty about the credential for this setup.
    pub fn start_with_server_password<'a>(
        session: Session<P>,
        auth: &Authentication,
        build: &ClientBuild<'_>,
        hardware_id: &str,
        current: A,
        authorize: impl FnOnce(&SetupBinding, &ClientBuild<'_>, &str) -> bool,
        (fields, provide_password): (
            ClientFields<'a>,
            impl FnOnce(&Authentication) -> Option<Zeroizing<String>>,
        ),
    ) -> Result<Self, Error> {
        // The encoder borrows the wire field through its synchronous submission.
        let wire = OnceCell::new();
        Self::start(
            session,
            auth,
            build,
            hardware_id,
            current,
            authorize,
            |auth| {
                let password =
                    provide_password(auth).ok_or(client_init::Error::InputUnavailable)?;
                if password.is_empty() {
                    return Err(client_init::Error::InvalidInput);
                }
                if password.len() > MAX_PASSWORD_BYTES {
                    return Err(client_init::Error::Limit);
                }
                let encoded = wire.get_or_init(|| encode_password(password));
                Ok(ClientInput {
                    nickname: fields.nickname,
                    output_hardware: fields.output_hardware,
                    default_channel: fields.default_channel,
                    server_password: Some(TransformedServerPassword::from_wire(encoded)?),
                    metadata: fields.metadata,
                    key_offset: fields.key_offset,
                    phonetic_nickname: fields.phonetic_nickname,
                })
            },
        )
    }
}

fn encode_password(password: Zeroizing<String>) -> Zeroizing<String> {
    // Wire compatibility with the pinned MIT HoneyBBQ handshake in docs/client-init.md.
    let mut digest = Zeroizing::new([0; 20]);
    Sha1::new_with_prefix(password.as_bytes()).finalize_into((&mut *digest).into());
    drop(password);

    let mut encoded = Zeroizing::new(String::with_capacity(28));
    let [prefix @ .., a, b] = &*digest;
    let digit = |index: u8| char::from(BASE64[usize::from(index)]);
    for &[a, b, c] in prefix.as_chunks::<3>().0 {
        encoded.push(digit(a >> 2));
        encoded.push(digit((a & 3) << 4 | b >> 4));
        encoded.push(digit((b & 15) << 2 | c >> 6));
        encoded.push(digit(c & 63));
    }
    encoded.push(digit(a >> 2));
    encoded.push(digit((a & 3) << 4 | b >> 4));
    encoded.push(digit((b & 15) << 2));
    encoded.push('=');
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::Aes128;
    use eax::{
        aead::{consts::U8, AeadInPlace, KeyInit},
        Eax,
    };
    use std::{cell::Cell, io, net::SocketAddr, num::NonZeroU64, task::Poll, time::Duration};
    use ts6_command_frames::{
        acks::CommandsWithAcks,
        established::{Binding, Established},
        Position,
    };
    use ts6_session::{
        control::{Command, Context, Error as ControlError},
        ports::{Clock, KeyPort},
        transport::{
            init1::MobileOs, Attempt, AuthenticatedPeer, Backend, Driver, Event, Failure,
            FailureOrigin, Frame, KeyRequest, PeerFingerprint, SetupToken, VerifiedPeer,
        },
    };

    const FINGERPRINT: [u8; 32] = [5; 32];
    const DEADLINE: Duration = Duration::from_secs(3);
    const POSITION: Position = Position {
        generation: 7,
        packet_id: 31,
    };

    fn id(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).unwrap()
    }

    fn context() -> Context {
        Context::new(id(1), id(2), id(3))
    }

    fn binding() -> Binding {
        Binding {
            session: 19,
            epoch: context().epoch.get(),
            peer: ([127, 0, 0, 1], 9987).into(),
        }
    }

    #[derive(Default)]
    struct MemoryPort {
        live: Cell<Option<Current>>,
        withdrawn: Cell<bool>,
        packet: Cell<Option<Vec<u8>>>,
    }

    impl MemoryPort {
        fn start<'a>(
            &'a self,
            setup: SetupBinding,
            auth: &Authentication,
            authorize: impl FnOnce() -> bool,
            provide: impl FnOnce(&Authentication) -> Option<Zeroizing<String>>,
        ) -> Result<Login<&'a Self, impl FnMut() -> Option<Current> + 'a>, Error> {
            let binding = binding();
            self.live.set(Some(Current {
                binding,
                context: auth.context(),
                token: auth.token(),
                fingerprint: PeerFingerprint::new(FINGERPRINT),
                now: Duration::ZERO,
            }));
            let frames =
                CommandsWithAcks::new([42; 64].into(), 1, POSITION, POSITION, POSITION, POSITION);
            let session = Session {
                transport: Established::new(frames, binding, DEADLINE, self).unwrap(),
                binding,
                setup,
                deadline: DEADLINE,
            };
            let build = ClientBuild::loopback_fixture(MobileOs::Android, "Synthetic", &[42; 64], 1)
                .unwrap();
            let fields = ClientFields {
                nickname: "Synthetic user",
                output_hardware: false,
                default_channel: "",
                metadata: "",
                key_offset: 17,
                phonetic_nickname: "",
            };
            Login::start_with_server_password(
                session,
                auth,
                &build,
                "synthetic-hwid",
                || self.live.get().filter(|_| !self.withdrawn.get()),
                |_, _, _| authorize(),
                (fields, provide),
            )
        }
    }

    impl Port for &MemoryPort {
        fn sample(&mut self) -> Option<(Binding, Duration)> {
            self.live.get().map(|live| (live.binding, live.now))
        }

        fn recv_from(&mut self, _: &mut [u8], _: Duration) -> io::Result<(usize, SocketAddr)> {
            Err(io::ErrorKind::WouldBlock.into())
        }

        fn send_to(&mut self, packet: &[u8], peer: SocketAddr, _: Duration) -> io::Result<usize> {
            assert_eq!(peer, binding().peer);
            assert!(self.packet.replace(Some(packet.to_vec())).is_none());
            Ok(packet.len())
        }
    }

    struct Fixture<'a, F> {
        setup: &'a Cell<Option<SetupBinding>>,
        run: Option<F>,
    }

    impl<F: FnOnce(SetupBinding, &Authentication)> Backend for Fixture<'_, F> {
        type Resolution = Attempt;
        type Connection = ();
        type Request = ();

        fn resolve(&mut self, attempt: Attempt, _: u64) -> Result<Attempt, Failure> {
            Ok(attempt)
        }

        fn poll_resolution(
            &mut self,
            attempt: &mut Attempt,
        ) -> Poll<Result<(Attempt, SocketAddr), Failure>> {
            Poll::Ready(Ok((*attempt, binding().peer)))
        }

        fn acquire(&mut self, _: NonZeroU64, _: SocketAddr) -> Result<(), Failure> {
            Ok(())
        }

        fn poll_peer(&mut self, _: &mut ()) -> Poll<Result<AuthenticatedPeer, Failure>> {
            Poll::Ready(Ok(AuthenticatedPeer {
                epoch: context().epoch,
                server: context().server,
                endpoint: binding().peer,
                fingerprint: PeerFingerprint::new(FINGERPRINT),
            }))
        }

        fn authenticate(&mut self, _: &mut (), auth: &Authentication) -> Result<(), Failure> {
            self.run.take().unwrap()(self.setup.take().unwrap(), auth);
            Ok(())
        }

        fn bind_context(&mut self, _: &mut (), _: Context) {
            unreachable!();
        }

        fn poll_frame(&mut self, _: &mut ()) -> Poll<Result<Frame, (FailureOrigin, Failure)>> {
            Poll::Pending
        }

        fn send(&mut self, _: &mut (), _: Command) -> Result<(), ControlError> {
            unreachable!();
        }

        fn quit(&mut self, _: &mut (), _: u64) -> Result<(), Failure> {
            unreachable!();
        }

        fn poll_quit(&mut self, _: &mut ()) -> Poll<Result<(), Failure>> {
            unreachable!();
        }
    }

    struct Keys(VerifiedPeer);

    impl KeyPort for Keys {
        fn unlock(&self, _: NonZeroU64, _: NonZeroU64) -> Result<NonZeroU64, ControlError> {
            Err(ControlError::Unverified)
        }

        fn verify_peer(&self, token: SetupToken) -> Result<(), Failure> {
            self.0.matches(token).then_some(()).ok_or(Failure::Stale)
        }

        fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, ControlError> {
            request
                .matches(&self.0)
                .then_some(id(9))
                .ok_or(ControlError::Unverified)
        }
    }

    struct FixedClock;

    impl Clock for FixedClock {
        fn now_ms(&self) -> u64 {
            0
        }
    }

    fn authenticated(run: impl FnOnce(SetupBinding, &Authentication)) {
        let setup = Cell::new(None);
        let mut driver = Driver::new(
            Fixture {
                setup: &setup,
                run: Some(run),
            },
            FixedClock,
        );
        driver.start(context(), None).unwrap();
        assert!(matches!(driver.poll(), Some((_, Event::Resolved(_)))));
        driver.approve(context(), binding().peer).unwrap();
        assert!(matches!(driver.poll(), Some((_, Event::Verified))));
        let mut peer = driver.take_verified_peer(context()).unwrap();
        setup.set(peer.take_client_init_binding());
        driver.authenticate(context(), &Keys(peer)).unwrap();
    }

    struct Record<'a> {
        bytes: &'a [u8],
        reads: &'a Cell<usize>,
        end_error: Option<io::ErrorKind>,
    }

    impl Read for Record<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            match (self.bytes.is_empty(), self.end_error) {
                (true, Some(error)) => Err(error.into()),
                _ => {
                    let count = out.len().min(1);
                    self.bytes.read(&mut out[..count])
                }
            }
        }
    }

    #[test]
    fn record_from_another_verified_setup_is_never_read() {
        authenticated(|_, original| {
            let reads = Cell::new(0);
            let provide = private_password_provider(
                original.token(),
                Record {
                    bytes: b"synthetic",
                    reads: &reads,
                    end_error: None,
                },
                9,
            );
            authenticated(|setup, other| {
                assert_ne!(original.token(), other.token());
                let port = MemoryPort::default();
                let result = port.start(setup, other, || true, provide);
                assert_eq!(reads.get(), 0);
                assert_eq!(
                    result.err(),
                    Some(Error::Encode(client_init::Error::InputUnavailable))
                );
                assert!(port.packet.take().is_none());
            });
        });
    }

    #[test]
    fn sends_padded_base64_of_exact_utf8_in_clientinit() {
        authenticated(|setup, auth| {
            let port = MemoryPort::default();
            let reads = Cell::new(0);
            // Decomposed accent, a four-byte code point and surrounding spaces.
            let bytes = "  Te\u{301}st \u{1f511}22  ".as_bytes();
            let provide = private_password_provider(
                auth.token(),
                Record {
                    bytes,
                    reads: &reads,
                    end_error: None,
                },
                bytes.len(),
            );
            let mut login = port
                .start(
                    setup,
                    auth,
                    || true,
                    |scoped| {
                        assert_eq!(scoped.token(), auth.token());
                        assert_eq!(scoped.handle(), id(9));
                        provide(scoped)
                    },
                )
                .unwrap();
            assert_eq!(reads.get(), bytes.len() + 1);
            login.step(id(1)).unwrap();

            let packet = port.packet.take().unwrap();
            let (tag, rest) = packet.split_at(8);
            let (header, ciphertext) = rest.split_at(5);
            assert_eq!(header, &[0, 31, 0, 1, 0x22]);
            // SHA-256 of client direction, command type, generation and fixture IV,
            // with the packet id XORed into the first two bytes of the key.
            let key = [
                250, 201, 205, 180, 62, 84, 170, 36, 56, 122, 177, 29, 139, 48, 200, 145,
            ];
            let nonce = [
                174, 157, 247, 196, 114, 103, 137, 192, 58, 132, 118, 203, 245, 224, 162, 214,
            ];
            let mut command = Zeroizing::new(ciphertext.to_vec());
            Eax::<Aes128, U8>::new((&key).into())
                .decrypt_in_place_detached((&nonce).into(), header, &mut command, tag.into())
                .unwrap();
            let command = std::str::from_utf8(&command).unwrap();
            assert!(command.starts_with(r"clientinit client_nickname=Synthetic\suser "));
            assert!(command.contains(r" client_server_password=w3yVg\/bxQlD79m24jP14xrdD+\/E= "));
        });
    }

    #[test]
    fn policy_denial_and_withdrawal_never_read_the_record() {
        for withdraw in [false, true] {
            authenticated(|setup, auth| {
                let port = MemoryPort::default();
                let reads = Cell::new(0);
                let bytes = b"synthetic";
                let provide = private_password_provider(
                    auth.token(),
                    Record {
                        bytes,
                        reads: &reads,
                        end_error: None,
                    },
                    bytes.len(),
                );
                let result = port.start(
                    setup,
                    auth,
                    || {
                        if withdraw {
                            port.withdrawn.set(true);
                        }
                        withdraw
                    },
                    provide,
                );
                let expected = if withdraw {
                    Error::Cancelled
                } else {
                    Error::Encode(client_init::Error::Unauthorized)
                };
                assert_eq!(result.err(), Some(expected));
                assert_eq!(reads.get(), 0);
                assert!(port.packet.take().is_none());
            });
        }
    }

    #[test]
    fn accepts_both_record_size_boundaries() {
        let max = [b'x'; MAX_PASSWORD_BYTES];
        for bytes in [b" ".as_slice(), max.as_slice()] {
            authenticated(|setup, auth| {
                let port = MemoryPort::default();
                let mut login = port
                    .start(
                        setup,
                        auth,
                        || true,
                        private_password_provider(auth.token(), bytes, bytes.len()),
                    )
                    .unwrap();
                login.step(id(1)).unwrap();
                assert!(port.packet.take().is_some());
            });
        }
    }

    #[test]
    fn invalid_records_fail_closed() {
        let oversized = [b'x'; MAX_PASSWORD_BYTES + 1];
        for (bytes, byte_len) in [
            (b"".as_slice(), 0),
            (b"", 1),
            (b"x", 2),
            (b"xy", 1),
            (b"x\0y", 3),
            (b"x\ry", 3),
            (b"x\ny", 3),
            (b"x\xffy", 3),
            (&oversized, MAX_PASSWORD_BYTES),
            (&oversized, MAX_PASSWORD_BYTES + 1),
        ] {
            authenticated(|setup, auth| {
                let port = MemoryPort::default();
                let reads = Cell::new(0);
                let provide = private_password_provider(
                    auth.token(),
                    Record {
                        bytes,
                        reads: &reads,
                        end_error: None,
                    },
                    byte_len,
                );
                let result = port.start(setup, auth, || true, provide);
                assert_eq!(
                    result.err(),
                    Some(Error::Encode(client_init::Error::InputUnavailable))
                );
                assert!(port.packet.take().is_none());
                if (1..=MAX_PASSWORD_BYTES).contains(&byte_len) {
                    assert_eq!(reads.get(), bytes.len().min(byte_len) + 1);
                } else {
                    assert_eq!(reads.get(), 0);
                }
            });
        }
    }

    #[test]
    fn read_errors_fail_closed_even_after_valid_bytes() {
        let bytes = b"synthetic";
        for (byte_len, error) in [
            (bytes.len() + 1, io::ErrorKind::UnexpectedEof),
            (bytes.len(), io::ErrorKind::WouldBlock),
            (bytes.len(), io::ErrorKind::Interrupted),
        ] {
            authenticated(|setup, auth| {
                let port = MemoryPort::default();
                let reads = Cell::new(0);
                let provide = private_password_provider(
                    auth.token(),
                    Record {
                        bytes,
                        reads: &reads,
                        end_error: Some(error),
                    },
                    byte_len,
                );
                let result = port.start(setup, auth, || true, provide);
                assert_eq!(
                    result.err(),
                    Some(Error::Encode(client_init::Error::InputUnavailable))
                );
                assert_eq!(reads.get(), bytes.len() + 1);
                assert!(port.packet.take().is_none());
            });
        }
    }

    #[test]
    fn unavailable_empty_and_oversized_passwords_fail_closed() {
        for (password, error) in [
            (None, client_init::Error::InputUnavailable),
            (
                Some(Zeroizing::new(String::new())),
                client_init::Error::InvalidInput,
            ),
            (
                Some(Zeroizing::new("é".repeat(MAX_PASSWORD_BYTES / 2 + 1))),
                client_init::Error::Limit,
            ),
        ] {
            authenticated(|setup, auth| {
                let port = MemoryPort::default();
                let result = port.start(setup, auth, || true, |_| password);
                assert_eq!(result.err(), Some(Error::Encode(error)));
                assert!(port.packet.take().is_none());
            });
        }
    }

    #[test]
    fn cancellation_during_provider_prevents_submission() {
        authenticated(|setup, auth| {
            let port = MemoryPort::default();
            let result = port.start(
                setup,
                auth,
                || true,
                |_| {
                    port.withdrawn.set(true);
                    Some(Zeroizing::new("synthetic".into()))
                },
            );
            assert_eq!(result.err(), Some(Error::Cancelled));
            assert!(port.packet.take().is_none());
        });
    }
}
