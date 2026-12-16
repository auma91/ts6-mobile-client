//! One approved disposable proof with optional session-key confirmation.
use super::{Cause, Config, Handoff, Scope};
use std::{
    cell::{Cell, RefCell},
    net::SocketAddr,
    rc::Rc,
    task::Poll,
};
use ts6_command_frames::{acks::CommandsWithAcks, clientek, opening::OpeningPositions, FrameError};
use ts6_peer_proof::{CandidateSession, DisposableClientEk, Ts6Self};
use ts6_session::{
    ports::Clock,
    transport::{
        init1::udp::{UdpProof, UdpProofHandoff},
        Attempt, Failure,
    },
};
use zeroize::Zeroizing;

type Activation<'a> = Box<dyn FnMut() -> Option<(Attempt, SocketAddr)> + 'a>;

struct Active<'a, C> {
    proof: UdpProof<C, Activation<'a>>,
    candidate: Rc<RefCell<CandidateSession<'a>>>,
    failure: Rc<Cell<Option<ts6_peer_proof::Error>>>,
    scope: Scope,
    positions: OpeningPositions,
    offset: u64,
    own: Ts6Self,
}

/// An unsent proof or one outstanding receipt. Drop to cancel.
pub struct ProofWait<'a, C> {
    active: Option<Active<'a, C>>,
}

/// Evidence of the session-key ACK only. Never use this as a Driver
/// verification or as authorization to release a credential.
pub struct Receipt<C>(Sent<C>);

/// The OS accepted clientek. This alone establishes no ACK, peer trust
/// or permission to send clientinit.
pub struct Sent<C> {
    socket: UdpProofHandoff<C>,
    scope: Scope,
    commands: CommandsWithAcks,
    offset: u64,
    own: Ts6Self,
}

impl<C: Clock> Receipt<C> {
    pub(crate) fn into_sent(self) -> Sent<C> {
        self.0
    }

    /// Move the original socket, exact next positions and matching identity
    /// offset together. Revalidate the independent trust and current approval
    /// on the same owner before any subsequent action.
    pub fn into_parts(
        self,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Result<(UdpProofHandoff<C>, CommandsWithAcks, u64, Ts6Self), Failure> {
        self.into_sent().into_parts(attempt, endpoint)
    }
}

impl<C: Clock> Sent<C> {
    pub(crate) fn into_parts(
        mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Result<(UdpProofHandoff<C>, CommandsWithAcks, u64, Ts6Self), Failure> {
        if attempt != self.scope.attempt {
            return Err(Failure::Stale);
        }
        if endpoint != self.scope.endpoint {
            return Err(Failure::Endpoint);
        }
        self.socket.check_live(attempt, endpoint)?;
        Ok((self.socket, self.commands, self.offset, self.own))
    }
}

impl<'a, C: Clock> ProofWait<'a, C> {
    pub(super) fn stage(
        mut handoff: Handoff<'a, C>,
        key: DisposableClientEk,
        config: &Config<'a>,
    ) -> Result<Self, Cause> {
        let scope = handoff.scope;
        scope.check_socket(&mut handoff.socket)?;
        if config.acks.client_id != 0 {
            return Err(Failure::Protocol.into());
        }
        let positions = handoff.positions.ok_or(Failure::InvalidState)?;
        let (candidate, packet, offset, own) =
            key.stage_exchange(handoff.candidate, |command| {
                clientek::seal(
                    command,
                    config.inputs.placeholder_key,
                    config.inputs.placeholder_nonce,
                )
            })?;
        let packet = packet.map_err(|_| Failure::Protocol)?;
        scope.check_socket(&mut handoff.socket)?;
        // UDP calls activation after approval at each I/O boundary. Check
        // the original candidate there, with one complete live sample for
        // the route, monotonic deadline and license window.
        let candidate = Rc::new(RefCell::new(candidate));
        let failure = Rc::new(Cell::new(None));
        let activate: Activation<'a> = {
            let owner = Rc::clone(&candidate);
            let failure = Rc::clone(&failure);
            Box::new(
                move || match owner.borrow_mut().recheck(scope.attempt, scope.endpoint) {
                    Ok(()) => Some((scope.attempt, scope.endpoint)),
                    Err(error) => {
                        failure.set(Some(error));
                        None
                    }
                },
            )
        };
        let proof = handoff
            .socket
            .into_proof(packet.as_bytes().to_vec(), activate)?;
        Ok(Self {
            active: Some(Active {
                proof,
                candidate,
                failure,
                scope,
                positions,
                offset,
                own,
            }),
        })
    }

    /// Authorize only the current proof and response on this exact setup,
    /// separately from the opening. Sample consent afresh, synchronously.
    /// Any terminal result consumes the exchange. No retry on uncertain I/O.
    pub fn poll(
        &mut self,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<Receipt<C>, Cause>> {
        self.poll_with(
            approve,
            |proof, check| proof.poll(check),
            |iv, positions, ack| CommandsWithAcks::after_clientek(iv, positions, &ack),
        )
        .map_ok(Receipt)
    }

    /// Choose from the first proof poll for peers waiting for clientinit.
    /// Leave the first server ACK unread and its framing position unused.
    pub(super) fn poll_sent(
        &mut self,
        approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<Sent<C>, Cause>> {
        self.poll_with(
            approve,
            |proof, check| proof.poll_sent(check).map_ok(|socket| (socket, ())),
            |iv, positions, ()| Ok(CommandsWithAcks::clientek_sent(iv, positions)),
        )
    }

    fn poll_with<T>(
        &mut self,
        mut approve: impl FnMut(Attempt, SocketAddr) -> bool,
        exchange: impl FnOnce(
            &mut UdpProof<C, Activation<'a>>,
            &mut dyn FnMut(Attempt, SocketAddr) -> bool,
        ) -> Poll<Result<(UdpProofHandoff<C>, T), Failure>>,
        frame: impl FnOnce(
            Zeroizing<[u8; 64]>,
            OpeningPositions,
            T,
        ) -> Result<CommandsWithAcks, FrameError>,
    ) -> Poll<Result<Sent<C>, Cause>> {
        let mut active = self.active.take().ok_or(Failure::InvalidState)?;
        let Scope { attempt, endpoint } = active.scope;
        let mut denied = None;
        let result = exchange(&mut active.proof, &mut |id, peer| {
            if !approve(id, peer) {
                denied = Some(Cause::ApprovalDenied);
                return false;
            }
            true
        });
        if let Some(error) = active.failure.take() {
            return Poll::Ready(Err(error.into()));
        }
        if let Some(error) = denied {
            return Poll::Ready(Err(error));
        }
        let (mut socket, response) = match result {
            Poll::Pending => {
                self.active = Some(active);
                return Poll::Pending;
            }
            Poll::Ready(result) => result?,
        };
        let mut frames = None;
        // Completion drops UDP's activation closure. The last approval
        // must run inside the candidate's final scope/window checks.
        drop(active.proof);
        let candidate = Rc::try_unwrap(active.candidate)
            .map_err(|_| Failure::InvalidState)?
            .into_inner();
        let mut approved = false;
        candidate.with_material(attempt, endpoint, |material| {
            frames = Some(frame(
                Zeroizing::new(*material.session_iv()),
                active.positions,
                response,
            ));
            approved = approve(attempt, endpoint);
        })?;
        if !approved {
            return Poll::Ready(Err(Cause::ApprovalDenied));
        }
        socket.check_live(attempt, endpoint)?;
        let commands = frames
            .ok_or(Failure::InvalidState)?
            .map_err(|_| Failure::Protocol)?;
        Poll::Ready(Ok(Sent {
            socket,
            scope: active.scope,
            commands,
            offset: active.offset,
            own: active.own,
        }))
    }
}
