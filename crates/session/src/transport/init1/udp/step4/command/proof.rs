use super::{
    check_scope, check_time, Attempt, Clock, CommandSocket, Datagram, Failure, Poll, SocketAddr,
    UdpCommandHandoff, UdpSocket, ACK_TYPE, INIT1_MAGIC,
};
use crate::transport::init1::udp::Mode;
use std::io::ErrorKind;

mod connected;
pub use connected::{ConnectedUdp, UdpSetupClock};

#[cfg(test)]
mod offer_tests;
#[cfg(test)]
mod tests;

// Eight-byte tag, big-endian Command ID 1 and client ID 0, NewProtocol | Command.
const CLIENTEK_HEADER: [u8; 5] = [0, 1, 0, 0, 0x22];
// Bound the encrypted body to the disposable encoder's envelope, well within
// one 500-byte datagram. Two literals, a Base64 public key and a Base64 DER
// signature (8..=72 bytes before encoding), allowing for slash escaping.
const MIN_PACKET: usize = 13 + 12 + 44 + 7 + 12;
const MAX_PACKET: usize = 13 + 12 + 2 * 44 + 7 + 2 * 96;
type Ack = [u8; 13];
type ProofOutput<C> = (UdpProofHandoff<C>, Ack);

/// One disposable proof on the original setup socket. Drop to cancel.
pub struct UdpProof<C, A> {
    active: Option<Proof<C, UdpSocket, A>>,
    local: Option<SocketAddr>,
}

impl<C: Clock> UdpCommandHandoff<C> {
    /// Consume the handoff and one preframed disposable `clientek` for this
    /// exact response. The caller must enforce origin, contents and public
    /// placeholder encryption. UDP validates the clear header (Command 1,
    /// client 0, type 0x22) and the encoder's 88..=312 byte datagram bounds.
    ///
    /// Transfer the original synchronous activation sampler, returning the
    /// current attempt and endpoint or None on withdrawal or uncertainty.
    /// Never substitute cached values. No datagrams are sent or received here.
    pub fn into_proof<A: FnMut() -> Option<(Attempt, SocketAddr)>>(
        self,
        clientek: Vec<u8>,
        activation: A,
    ) -> Result<UdpProof<C, A>, Failure> {
        let held = self.held.ok_or(Failure::InvalidState)?;
        let local = match held.bound.mode {
            Mode::Connected | Mode::ClientEk => Some(held.bound.local_addr()?),
            Mode::Loopback => None,
        };
        Ok(UdpProof {
            active: Some(Proof::new(held, clientek, activation)?),
            local,
        })
    }
}

impl<C: Clock, A: FnMut() -> Option<(Attempt, SocketAddr)>> UdpProof<C, A> {
    /// Supply fresh, explicit consent for this proof and its ACK on every
    /// call to `approve`. Both callbacks must be bounded and synchronous.
    /// Only Pending permits another turn. A late withdrawal closes the
    /// socket but cannot undo a send already accepted by the OS.
    /// Keep using the same poll method for the entire attempt.
    ///
    /// Any queued input before an offer or immediately after the first ACK
    /// fails closed. Queue order cannot prove freshness. Success yields the
    /// held socket and one untrusted 13-byte ACK candidate. The separate
    /// authenticator must verify its tag, sequence and target before use.
    pub fn poll(
        &mut self,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<ProofOutput<C>, Failure>> {
        Proof::poll(&mut self.active, approve).map_ok(|(held, ack)| (self.handoff(held), ack))
    }

    /// For peers that wait for login, return the original socket once the OS
    /// accepts the complete disposable `clientek` and all post-send checks pass.
    /// Check for queued input before each offer. Perform no receive after send.
    ///
    /// Use this method from the first poll. Switching methods during a pending
    /// proof closes the socket and returns `InvalidState`. Supply fresh,
    /// explicit consent on every approval call. Approval and activation
    /// sampling must be bounded and synchronous. Only a would-block send
    /// permits a retry with fresh consent.
    /// Late withdrawal closes the socket even if the OS accepted the datagram.
    ///
    /// The handoff grants no peer trust or authority to use credentials or log in.
    pub fn poll_sent(
        &mut self,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<UdpProofHandoff<C>, Failure>> {
        Proof::poll_sent(&mut self.active, approve).map_ok(|held| self.handoff(held))
    }

    /// Send on a revision-only opening with the same consent and activation
    /// checks as [Self::poll_sent]. Close the socket on completion and leave
    /// any server ACK unread. Ready is terminal.
    pub fn poll_disposable(
        &mut self,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<(), Failure>> {
        Proof::poll_disposable(&mut self.active, approve)
    }

    fn handoff(&self, held: CommandSocket<C, UdpSocket>) -> UdpProofHandoff<C> {
        UdpProofHandoff {
            held: Some(held),
            local: self.local,
            origin: std::sync::Arc::new(()),
            verified: None,
        }
    }
}

/// Holds the original socket after a disposable proof exchange. Grants no
/// peer trust or authority to use credentials or log in.
pub struct UdpProofHandoff<C> {
    held: Option<CommandSocket<C, UdpSocket>>,
    local: Option<SocketAddr>,
    origin: std::sync::Arc<()>,
    verified: Option<crate::transport::SetupToken>,
}

impl<C: Clock> UdpProofHandoff<C> {
    /// A non-authorizing witness for state split off this particular handoff.
    /// Compare with Weak::ptr_eq before reuniting it. A retained weak reference
    /// prevents address reuse even if the first socket has already closed.
    pub fn origin(&self) -> std::sync::Weak<()> {
        std::sync::Arc::downgrade(&self.origin)
    }

    /// Recheck the original scope, peer and deadline. An error closes the socket.
    pub fn check_live(&mut self, attempt: Attempt, endpoint: SocketAddr) -> Result<(), Failure> {
        CommandSocket::check_live(&mut self.held, attempt, endpoint)
    }
}

struct Proof<C, S, A> {
    held: CommandSocket<C, S>,
    activation: A,
    mode: Option<ProofMode>,
    // None means the complete datagram was sent. Never offer it again.
    unsent: Option<Box<[u8]>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProofMode {
    AwaitAck,
    Sent,
    Disposable,
}

impl<C: Clock, S: Datagram, A: FnMut() -> Option<(Attempt, SocketAddr)>> Proof<C, S, A> {
    fn new(held: CommandSocket<C, S>, packet: Vec<u8>, activation: A) -> Result<Self, Failure> {
        check_time(&held.clock, held.deadline_ms)?;
        if !(MIN_PACKET..=MAX_PACKET).contains(&packet.len())
            || packet[8..13] != CLIENTEK_HEADER
            || packet.starts_with(INIT1_MAGIC)
        {
            return Err(Failure::Protocol);
        }
        Ok(Self {
            held,
            activation,
            mode: None,
            unsent: Some(packet.into_boxed_slice()),
        })
    }

    fn poll(
        active: &mut Option<Self>,
        mut approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> super::CommandPoll<C, S, Ack> {
        let mut proof = Self::take_for(active, ProofMode::AwaitAck)?;
        if proof.unsent.is_some() {
            proof.offer(&mut approve)?;
        } else if let Some(ack) = proof.receive(&mut approve)? {
            // Do not choose between multiple queued candidates.
            if proof.receive(&mut approve)?.is_some() {
                return Poll::Ready(Err(Failure::Protocol));
            }
            return Poll::Ready(Ok((proof.held, ack)));
        }
        *active = Some(proof);
        Poll::Pending
    }

    fn poll_sent(
        active: &mut Option<Self>,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<CommandSocket<C, S>, Failure>> {
        Self::poll_send(active, ProofMode::Sent, approve)
    }

    fn poll_disposable(
        active: &mut Option<Self>,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<(), Failure>> {
        Self::poll_send(active, ProofMode::Disposable, approve).map_ok(drop)
    }

    fn poll_send(
        active: &mut Option<Self>,
        mode: ProofMode,
        mut approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<CommandSocket<C, S>, Failure>> {
        let mut proof = Self::take_for(active, mode)?;
        proof.offer(&mut approve)?;
        if proof.unsent.is_none() {
            if mode == ProofMode::Disposable {
                // Keep the final consent sample inside the live license and
                // route checks even when no session material is handed off.
                proof.check_activation()?;
                let bound = &proof.held.bound;
                let approved = approve(bound.attempt, bound.endpoint);
                proof.check_activation()?;
                if !approved {
                    return Poll::Ready(Err(Failure::Stale));
                }
            }
            return Poll::Ready(Ok(proof.held));
        }
        *active = Some(proof);
        Poll::Pending
    }

    fn take_for(active: &mut Option<Self>, mode: ProofMode) -> Result<Self, Failure> {
        let mut proof = active.take().ok_or(Failure::InvalidState)?;
        if matches!(proof.held.bound.mode, Mode::ClientEk) != (mode == ProofMode::Disposable)
            || proof.mode.is_some_and(|selected| selected != mode)
        {
            return Err(Failure::InvalidState);
        }
        proof.mode = Some(mode);
        Ok(proof)
    }

    fn offer(
        &mut self,
        approve: &mut impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Result<(), Failure> {
        // Even after WouldBlock, reject anything queued before the send.
        // An empty queue cannot rule out a delayed or forged response.
        if self.receive(approve)?.is_some() {
            return Err(Failure::Protocol);
        }
        self.send(approve)
    }

    fn check(
        &mut self,
        approve: &mut impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Result<(), Failure> {
        let bound = &self.held.bound;
        if !approve(bound.attempt, bound.endpoint) {
            return Err(Failure::Stale);
        }
        self.check_activation()
    }

    fn check_activation(&mut self) -> Result<(), Failure> {
        let bound = &self.held.bound;
        let (attempt, endpoint) = (self.activation)().ok_or(Failure::Stale)?;
        check_scope(bound.attempt, bound.endpoint, attempt, endpoint)?;
        check_time(&self.held.clock, self.held.deadline_ms)?;
        bound.check_peer()
    }

    fn send(
        &mut self,
        approve: &mut impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Result<(), Failure> {
        let packet = self.unsent.take().ok_or(Failure::InvalidState)?;
        self.check(approve)?;
        let bound = &mut self.held.bound;
        // Only WouldBlock permits another offer, even on an interrupted write.
        let sent = match bound.mode {
            Mode::Loopback => bound.socket.send_to(&packet, bound.endpoint),
            Mode::Connected | Mode::ClientEk => bound.socket.send(&packet),
        };
        self.check(approve)?;
        match sent {
            Ok(len) if len == packet.len() => Ok(()),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                self.unsent = Some(packet);
                Ok(())
            }
            _ => Err(Failure::Lost),
        }
    }

    fn receive(
        &mut self,
        approve: &mut impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Result<Option<Ack>, Failure> {
        self.check(approve)?;
        let bound = &mut self.held.bound;
        // Keep the full UDP buffer so an oversized prefix cannot pass as an ACK.
        let received = bound.socket.recv_from(&mut bound.buffer);
        self.check(approve)?;
        let bound = &self.held.bound;
        match received {
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(_) => Err(Failure::Lost),
            Ok((_, source)) if source != bound.endpoint => Err(Failure::Endpoint),
            Ok((len, _)) => {
                let ack: Ack = bound
                    .buffer
                    .get(..len)
                    .ok_or(Failure::Protocol)?
                    .try_into()
                    .map_err(|_| Failure::Protocol)?;
                if ack[10] != ACK_TYPE || ack.starts_with(INIT1_MAGIC) {
                    return Err(Failure::Protocol);
                }
                Ok(Some(ack))
            }
        }
    }
}

#[cfg(test)]
#[test]
fn a_closed_handoff_cannot_be_replaced_with_identical_coordinates() {
    let fresh = || UdpProofHandoff::<UdpSetupClock> {
        held: None,
        local: Some(([127, 0, 0, 1], 9987).into()),
        origin: std::sync::Arc::new(()),
        verified: None,
    };
    let first = fresh();
    let origin = first.origin();
    assert!(origin.ptr_eq(&first.origin()));
    drop(first);
    let replacement = fresh();
    assert!(!origin.ptr_eq(&replacement.origin()));
}
