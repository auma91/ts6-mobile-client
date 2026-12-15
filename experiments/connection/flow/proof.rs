//! One approved disposable proof and its session-key receipt.
use super::{Cause, Config, Handoff, Scope};
use std::{net::SocketAddr, task::Poll};
use ts6_command_frames::{acks::CommandsWithAcks, clientek, opening::OpeningPositions};
use ts6_peer_proof::{CandidateSession, DisposableClientEk};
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
    candidate: CandidateSession<'a>,
    scope: Scope,
    positions: OpeningPositions,
    offset: u64,
}

/// An unsent proof or one outstanding receipt. Drop to cancel.
pub struct ProofWait<'a, C> {
    active: Option<Active<'a, C>>,
}

/// Evidence of the session-key ACK only. Never use this as a Driver
/// verification or as authorization to release a credential.
pub struct Receipt<C> {
    socket: UdpProofHandoff<C>,
    scope: Scope,
    commands: CommandsWithAcks,
    offset: u64,
}

impl<C: Clock> Receipt<C> {
    /// Move the original socket, exact next positions and matching identity
    /// offset together. Revalidate the independent trust and current approval
    /// on the same owner before any subsequent action.
    pub fn into_parts(
        mut self,
        attempt: Attempt,
        endpoint: SocketAddr,
    ) -> Result<(UdpProofHandoff<C>, CommandsWithAcks, u64), Failure> {
        if attempt != self.scope.attempt {
            return Err(Failure::Stale);
        }
        if endpoint != self.scope.endpoint {
            return Err(Failure::Endpoint);
        }
        self.socket.check_live(attempt, endpoint)?;
        Ok((self.socket, self.commands, self.offset))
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
        let (candidate, packet, offset) = key.stage_exchange(handoff.candidate, |command| {
            clientek::seal(
                command,
                config.inputs.placeholder_key,
                config.inputs.placeholder_nonce,
            )
        })?;
        let packet = packet.map_err(|_| Failure::Protocol)?;
        scope.check_socket(&mut handoff.socket)?;
        let sample = config.active;
        let activate: Activation<'a> = Box::new(move || {
            let current = sample()?;
            Some((current.attempt, current.endpoint))
        });
        let proof = handoff
            .socket
            .into_proof(packet.as_bytes().to_vec(), activate)?;
        Ok(Self {
            active: Some(Active {
                proof,
                candidate,
                scope,
                positions,
                offset,
            }),
        })
    }

    /// Authorize only the current proof and response on this exact setup,
    /// separately from the opening. Sample consent afresh, synchronously.
    /// Any terminal result consumes the exchange. No retry on uncertain I/O.
    pub fn poll(
        &mut self,
        mut approve: impl FnMut(Attempt, SocketAddr) -> bool,
    ) -> Poll<Result<Receipt<C>, Cause>> {
        let mut active = self.active.take().ok_or(Failure::InvalidState)?;
        let Scope { attempt, endpoint } = active.scope;
        let mut denied = None;
        let result = active.proof.poll(|id, peer| {
            if !approve(id, peer) {
                denied = Some(Cause::ApprovalDenied);
                return false;
            }
            if let Err(error) = active.candidate.recheck(id, peer) {
                denied = Some(error.into());
                return false;
            }
            true
        });
        if let Some(error) = denied {
            return Poll::Ready(Err(error));
        }
        let (mut socket, ack) = match result {
            Poll::Pending => {
                self.active = Some(active);
                return Poll::Pending;
            }
            Poll::Ready(result) => result?,
        };
        let mut frames = None;
        active
            .candidate
            .with_material(attempt, endpoint, |material| {
                frames = Some(CommandsWithAcks::after_clientek(
                    Zeroizing::new(*material.session_iv()),
                    active.positions,
                    &ack,
                ));
            })?;
        if !approve(attempt, endpoint) {
            return Poll::Ready(Err(Cause::ApprovalDenied));
        }
        socket.check_live(attempt, endpoint)?;
        let commands = frames
            .ok_or(Failure::InvalidState)?
            .map_err(|_| Failure::Protocol)?;
        Poll::Ready(Ok(Receipt {
            socket,
            scope: active.scope,
            commands,
            offset: active.offset,
        }))
    }
}
