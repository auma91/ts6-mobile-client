//! One Init1 exchange through unconfirmed agreement. No trust grant.
#![forbid(unsafe_code)]

pub mod channel;
pub mod direct;
pub mod flow;
pub mod profile;

use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
    task::Poll,
};
use ts6_command_frames::opening::{
    OpeningEvent, OpeningPositions, OpeningReceiver, OpeningWithAcks,
};
use ts6_peer_proof::{derive_candidate, ActiveSetup, CandidateSession, Error, SessionMaterial};
use ts6_session::{
    ports::Clock,
    transport::{
        init1::udp::{
            InitialCommandDeframer, UdpCommandHandoff, UdpCommandReceive, UdpIssuedResponse,
        },
        Attempt, Failure,
    },
};

/// Caller-selected public framing inputs and independently obtained configuration.
/// Never learn the pin or root from the command being processed.
#[derive(Clone, Copy)]
pub struct Inputs<'a> {
    pub first_id: u16,
    pub placeholder_key: [u8; 16],
    pub placeholder_nonce: [u8; 16],
    pub pin: &'a [u8],
    pub authorized_root: &'a [u8; 32],
}

/// Opt in only when the owner authorizes ACK traffic on this exact setup.
/// Neither ID comes from the untrusted incoming command.
#[derive(Clone, Copy)]
pub struct AckConfig {
    pub first_ack_id: u16,
    pub client_id: u16,
}

/// Recognize an untrusted server ACK envelope for discard during pre-key Command receive.
pub fn pre_key_ack(bytes: &[u8]) -> bool {
    // Eight-byte tag, two-byte packet ID, type byte and two-byte payload.
    bytes.len() == 13 && matches!(bytes[10], 0x06 | 0x86)
}

enum Deframer {
    Passive(OpeningReceiver),
    Acknowledging {
        receiver: OpeningWithAcks,
        pending: Option<[u8; 15]>,
        completed: Arc<OnceLock<OpeningPositions>>,
    },
}

impl InitialCommandDeframer for Deframer {
    fn receive(&mut self, datagram: &[u8]) -> Result<Option<Vec<u8>>, Failure> {
        if matches!(
            self,
            Self::Acknowledging {
                pending: Some(_),
                ..
            }
        ) {
            return Err(Failure::InvalidState);
        }
        if pre_key_ack(datagram) {
            return Ok(None);
        }
        // Even gaps and tag failures end this probe. Never restart or fall back.
        let event = match self {
            Self::Passive(receiver) => receiver.receive(datagram).map_err(|_| Failure::Protocol)?,
            Self::Acknowledging {
                receiver,
                pending,
                completed,
            } => {
                let (event, packet) = receiver.receive(datagram).map_err(|_| Failure::Protocol)?;
                let ack = packet
                    .as_bytes()
                    .try_into()
                    .map_err(|_| Failure::Protocol)?;
                if matches!(event, OpeningEvent::Complete(_)) {
                    let positions = receiver
                        .completed_positions()
                        .ok_or(Failure::InvalidState)?;
                    completed
                        .set(positions)
                        .map_err(|_| Failure::InvalidState)?;
                }
                *pending = Some(ack);
                event
            }
        };
        match event {
            OpeningEvent::Pending | OpeningEvent::Retransmission => Ok(None),
            OpeningEvent::Complete(command) => Ok(Some(command.as_bytes().to_vec())),
        }
    }

    fn take_ack(&mut self) -> Option<[u8; 15]> {
        match self {
            Self::Passive(_) => None,
            Self::Acknowledging { pending, .. } => pending.take(),
        }
    }
}

// Pin the owner's initial scope as well as checking the original UDP binding.
// Unix time is always sampled afresh by peer-proof.
#[derive(Clone, Copy)]
struct Scope {
    attempt: Attempt,
    endpoint: SocketAddr,
}

impl Scope {
    fn check(self, current: Option<ActiveSetup>) -> Result<(), Error> {
        let current = current.ok_or(Error::SetupExpiredOrChanged)?;
        if current.attempt != self.attempt {
            return Err(Error::Init1(Failure::Stale));
        }
        if current.endpoint != self.endpoint {
            return Err(Error::Init1(Failure::Endpoint));
        }
        Ok(())
    }

    fn check_socket(self, socket: &mut UdpCommandHandoff<impl Clock>) -> Result<(), Error> {
        socket
            .check_live(self.attempt, self.endpoint)
            .map_err(Error::Init1)
    }
}

/// One serialized owner. Drop immediately on cancellation, including between polls.
pub struct Probe<'a, C, A> {
    active: Option<(UdpCommandReceive<C, Deframer>, A)>,
    completed: Option<Arc<OnceLock<OpeningPositions>>>,
    scope: Scope,
    pin: &'a [u8],
    root: &'a [u8; 32],
}

impl<'a, C: Clock + 'a, A: FnMut() -> Option<ActiveSetup> + 'a> Probe<'a, C, A> {
    /// Use only with consent for this build, route and exchange (including
    /// the session driver's exact challenge replay). This probe sends no ACKs.
    /// On every call read the owner's current attempt, endpoint and Unix time.
    /// Return None on cancellation or uncertainty. Never reuse attempt IDs.
    pub fn new(
        issued: UdpIssuedResponse<C>,
        inputs: Inputs<'a>,
        activation: A,
    ) -> Result<Self, Error> {
        Self::start(issued, inputs, None, activation)
    }

    /// Same owner contract as [Self::new], with explicit pre-key ACKs.
    /// An ACK only confirms fragment receipt. It precedes pin verification
    /// and is never evidence of server identity or client admission.
    pub fn with_acks(
        issued: UdpIssuedResponse<C>,
        inputs: Inputs<'a>,
        acks: AckConfig,
        activation: A,
    ) -> Result<Self, Error> {
        Self::start(issued, inputs, Some(acks), activation)
    }

    fn start(
        issued: UdpIssuedResponse<C>,
        inputs: Inputs<'a>,
        acks: Option<AckConfig>,
        mut activation: A,
    ) -> Result<Self, Error> {
        if inputs.pin.is_empty() {
            return Err(Error::MissingPin);
        }
        let live = activation().ok_or(Error::SetupExpiredOrChanged)?;
        let opening = match acks {
            None => Deframer::Passive(OpeningReceiver::new(
                inputs.first_id,
                inputs.placeholder_key,
                inputs.placeholder_nonce,
            )),
            Some(ids) => Deframer::Acknowledging {
                receiver: OpeningWithAcks::new(
                    inputs.first_id,
                    ids.first_ack_id,
                    ids.client_id,
                    inputs.placeholder_key,
                    inputs.placeholder_nonce,
                ),
                pending: None,
                completed: Arc::default(),
            },
        };
        // UDP can defer the final write across polls and drops the deframer
        // before calling agreement. Share only this attempt's completion.
        let completed = match &opening {
            Deframer::Passive(_) => None,
            Deframer::Acknowledging { completed, .. } => Some(Arc::clone(completed)),
        };
        let receive = issued.into_command_receive(opening).map_err(Error::Init1)?;
        Ok(Self {
            active: Some((receive, activation)),
            completed,
            scope: Scope {
                attempt: live.attempt,
                endpoint: live.endpoint,
            },
            pin: inputs.pin,
            root: inputs.authorized_root,
        })
    }

    /// Advance one bounded receive turn. Only Pending permits another turn.
    /// Every Ready consumes the exchange, including proof and scope failures.
    pub fn poll(&mut self) -> Poll<Result<Handoff<'a, C>, Error>> {
        let (mut receive, mut activation) = self
            .active
            .take()
            .ok_or(Error::Init1(Failure::InvalidState))?;
        let completed = self.completed.take();
        self.scope.check(activation())?;
        // Move the same sampler into the candidate only on a complete command.
        let mut sampler = Some(activation);
        let result = receive.poll(
            self.scope.attempt,
            self.scope.endpoint,
            |response, attempt, source, bytes| {
                let sample = sampler.take().ok_or(Failure::InvalidState)?;
                // Keep proof errors distinct while letting UDP check the deadline
                // after synchronous derivation, even when derivation failed.
                Ok(derive_candidate(
                    response,
                    attempt,
                    source,
                    bytes,
                    Some(self.pin),
                    self.root,
                    sample,
                ))
            },
        );
        match result {
            Poll::Pending => {
                let activation = sampler.ok_or(Error::Init1(Failure::InvalidState))?;
                self.active = Some((receive, activation));
                self.completed = completed;
                Poll::Pending
            }
            Poll::Ready(result) => {
                let (mut socket, candidate) = result.map_err(Error::Init1)?;
                let candidate = candidate?;
                self.scope.check_socket(&mut socket)?;
                let positions = match completed {
                    Some(slot) => Some(*slot.get().ok_or(Error::Init1(Failure::InvalidState))?),
                    None => None,
                };
                Poll::Ready(Ok(Handoff {
                    socket,
                    candidate,
                    positions,
                    scope: self.scope,
                }))
            }
        }
    }
}

/// Holds the original private socket and a replayable, unconfirmed candidate.
/// Consume immediately on the same owner or drop to cancel.
pub struct Handoff<'a, C> {
    socket: UdpCommandHandoff<C>,
    candidate: CandidateSession<'a>,
    positions: Option<OpeningPositions>,
    scope: Scope,
}

impl<C: Clock> Handoff<'_, C> {
    /// First unused server Command and client ACK positions after the final
    /// ACK write and agreement. Passive probes return None. This metadata
    /// grants neither trust nor permission to send or receive traffic.
    pub fn opening_positions(&self) -> Option<OpeningPositions> {
        self.positions
    }

    /// Check a one-use local proof with the key that supplied the issued
    /// step 4. Nothing is sent and success does not establish peer trust.
    pub fn inspect_proof(mut self, key: ts6_peer_proof::DisposableClientEk) -> Result<(), Error> {
        self.scope.check_socket(&mut self.socket)?;
        let result = key.inspect(self.candidate);
        self.scope.check_socket(&mut self.socket)?;
        result
    }

    /// Borrow once for bounded local work. Never copy, log or retain bytes.
    /// No identity, password, login or application traffic is authorized.
    /// A late return fails and cannot undo callback side effects.
    pub fn with_material(mut self, inspect: impl FnOnce(&SessionMaterial)) -> Result<(), Error> {
        self.scope.check_socket(&mut self.socket)?;
        let result = self
            .candidate
            .with_material(self.scope.attempt, self.scope.endpoint, inspect);
        self.scope.check_socket(&mut self.socket)?;
        result
    }
}

pub mod login;
pub mod media;

#[cfg(test)]
mod tests;
