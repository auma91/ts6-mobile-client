//! Session-owned classic file connections. Only the submitting backend gets
//! the [Negotiation]. Seal the observed response before reporting a positive
//! ACK. After acknowledgement, independently approve the exact [Route] and
//! call [Files::connect_transfer] with the receipt alone.
//! Drive [Files::poll_transfer] and [Files::tick] on the serialized owner.
//! The sealed route expires even while awaiting consent or connection. A
//! verified socket has one idle interval to write its token. File data gets
//! its own idle interval only after a timely handoff, always within the route.

use super::*;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock, Weak};
use std::task::Poll;

#[cfg(test)]
mod tests;

/// Opaque operation identity, including across owners and reused request IDs.
/// Copies identify the same registration and confer no dialing authority.
#[derive(Clone)]
pub struct Proof(Arc<()>);

impl PartialEq for Proof {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Proof {}

/// Private backend handle for one response's token. Compare it at write
/// time. The underlying secret stays in the adapter until use or retirement.
#[derive(PartialEq, Eq)]
pub struct Token {
    proof: Proof,
    handle: Id,
}

struct Response {
    route: Route,
    token: Token,
}

/// Unique return path for the original backend request. Neither the
/// registration proof nor a copy of the command can recreate this handle.
pub struct Negotiation {
    proof: Proof,
    reply: Weak<OnceLock<Response>>,
}

impl Negotiation {
    pub fn proof(&self) -> &Proof {
        &self.proof
    }

    /// Consume at response origin with the backend's opaque token handle.
    /// Keep the returned binding with that token under the original proof.
    /// A retired request cannot accept a late reply.
    pub fn respond(self, route: Route, handle: Id) -> Result<Token, IoError> {
        let reply = self.reply.upgrade().ok_or(IoError)?;
        reply
            .set(Response {
                route,
                token: Token {
                    proof: self.proof.clone(),
                    handle,
                },
            })
            .map_err(|_| IoError)?;
        Ok(Token {
            proof: self.proof,
            handle,
        })
    }
}

/// Exact approved scope. Keep endpoints out of logs. The absolute deadline
/// uses the Files monotonic clock and is never extended by progress.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub id: ReceiptId,
    pub channel: ChannelId,
    pub file: Id,
    pub direction: Direction,
    pub bytes: u64,
    pub endpoint: SocketAddr,
    pub deadline_ms: u64,
}

impl Route {
    fn matches(self, active: &Active) -> bool {
        let target = active.offer.target;
        let ip = self.endpoint.ip().to_canonical();
        self.id == active.progress.id
            && self.channel == target.channel
            && self.file == target.selection.file
            && self.direction == target.selection.direction
            && self.bytes == active.progress.total
            && self.endpoint.port() != 0
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && ip != Ipv4Addr::BROADCAST
    }
}

/// One call only. Neither a registration nor a wire response can construct it.
pub struct Open<'a> {
    proof: &'a Proof,
    route: Route,
}

impl Open<'_> {
    pub fn proof(&self) -> &Proof {
        self.proof
    }

    pub fn route(&self) -> Route {
        self.route
    }
}

/// Issued only to the owned connection after matching its registration
/// and checking its actual numeric peer. No token bytes cross this boundary.
pub struct WriteToken<'a> {
    proof: &'a Proof,
    token: &'a Token,
    route: Route,
    deadline_ms: u64,
}

impl WriteToken<'_> {
    pub fn token(&self) -> &Token {
        self.token
    }

    pub fn proof(&self) -> &Proof {
        self.proof
    }

    pub fn route(&self) -> Route {
        self.route
    }

    /// Exclusive write limit on the Files clock. The approved route retains
    /// its original absolute expiry even when the idle budget ends earlier.
    pub fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }
}

/// Bounded, nonblocking and non-reentrant. No implicit sockets, DNS, retries,
/// redirects, detached work or logging. Check the same monotonic deadline at
/// the actual side-effect boundary. No resources may escape a failed call.
pub trait Port: Send {
    /// Reserve by proof before submission. No I/O. Even a partial failure
    /// is followed by retire for this proof.
    fn register(&mut self, id: ReceiptId, proof: Proof) -> Result<(), IoError>;
    /// Dial exactly once. Do not write or queue any secrets here.
    fn open(&mut self, permit: Open<'_>) -> Result<Box<dyn Connection>, IoError>;
    /// Cancel registration and discard its private state, even before ACK.
    fn retire(&mut self, proof: Proof);
}

/// Exclusive handle to one immutable socket. Drop synchronously cancels
/// setup, closes the socket and purges queued work, including on errors.
pub trait Connection: Send {
    /// Report the proof captured at dial and the actual connected peer.
    fn poll_connected(&mut self) -> Poll<Result<(Proof, SocketAddr), IoError>>;
    /// Consume only this registration's token on this socket, once. Check
    /// the binding and require `now_ms < permit.deadline_ms()` at the actual
    /// write, after any preparation. Until drop, expose only the resulting
    /// data stream to FileIo under the matching receipt.
    fn write_token(&mut self, permit: WriteToken<'_>) -> Result<(), IoError>;
}

enum State {
    Registered,
    Approved,
    Connecting(Box<dyn Connection>),
    Connected { _connection: Box<dyn Connection> },
    // Consume before calling the port. Even an unwind cannot reissue a permit.
    Spent,
}

pub(super) struct Gate {
    proof: Proof,
    // The backend has only a weak, single-use writer. Retirement invalidates
    // it even if another transfer subsequently reuses every public field.
    response: Arc<OnceLock<Response>>,
    state: State,
}

impl Gate {
    pub(super) fn register(
        port: &mut dyn Port,
        id: ReceiptId,
    ) -> Result<(Self, Negotiation), IoError> {
        let proof = Proof(Arc::new(()));
        if let Err(error) = port.register(id, proof.clone()) {
            port.retire(proof);
            return Err(error);
        }
        let gate = Self {
            proof: proof.clone(),
            response: Arc::new(OnceLock::new()),
            state: State::Registered,
        };
        let reply = Arc::downgrade(&gate.response);
        Ok((gate, Negotiation { proof, reply }))
    }

    fn response(&self) -> Result<&Response, Error> {
        self.response.get().ok_or(control::Error::NotReady.into())
    }

    pub(super) fn connected(&self) -> bool {
        matches!(self.state, State::Connected { .. })
    }

    pub(super) fn deadline_ms(&self) -> Option<u64> {
        // A consumed permit without a connection is already expired at any time.
        if matches!(self.state, State::Spent) {
            return Some(0);
        }
        self.response.get().map(|r| r.route.deadline_ms)
    }

    fn authorize_socket(
        &mut self,
        proof: Proof,
        peer: SocketAddr,
        idle_ms: Id,
        clock: &impl Clock,
    ) -> Result<u64, Error> {
        let State::Connecting(mut connection) = std::mem::replace(&mut self.state, State::Spent)
        else {
            return Err(control::Error::NotReady.into());
        };
        let response = self.response()?;
        if proof != self.proof || peer != response.route.endpoint {
            return Err(control::Error::WrongTarget.into());
        }
        let absolute = response.route.deadline_ms;
        let now = clock.now_ms();
        if now >= absolute {
            return Err(control::Error::Stale.into());
        }
        let idle_deadline = now.saturating_add(idle_ms.get());
        let deadline_ms = absolute.min(idle_deadline);
        let result = connection.write_token(WriteToken {
            proof: &self.proof,
            token: &response.token,
            route: response.route,
            deadline_ms,
        });
        // A late return cannot unlock data or renew an expired budget, even
        // when the port reports that the write succeeded.
        let ready_at = clock.now_ms();
        if ready_at >= deadline_ms {
            return Err(if idle_deadline <= absolute {
                Error::IdleTimeout
            } else {
                control::Error::Stale.into()
            });
        }
        result?;
        self.state = State::Connected {
            _connection: connection,
        };
        Ok(ready_at)
    }

    pub(super) fn retire(self, port: &mut dyn Port) {
        drop(self.response);
        drop(self.state);
        port.retire(self.proof);
    }
}

impl Active {
    pub(super) fn check_response(&self) -> Result<(), Error> {
        let Some(gate) = &self.gate else {
            return Ok(());
        };
        if !gate.response()?.route.matches(self) {
            return Err(control::Error::WrongTarget.into());
        }
        Ok(())
    }

    fn gate(&mut self) -> Result<&mut Gate, Error> {
        if self.progress.status == Status::AwaitingAck {
            return Err(control::Error::NotReady.into());
        }
        self.gate.as_mut().ok_or(control::Error::Unsupported.into())
    }
}

impl<T: Transport, A: AudioSource, C: Clock, I: FileIo> Files<T, A, C, I> {
    /// Install before admission. All transfers on this owner require the
    /// handoff, including after reconnect. The port cannot be replaced.
    pub fn with_egress(
        control: Control<T, A, C>,
        io: I,
        clock: C,
        idle_ms: Id,
        port: impl Port + 'static,
    ) -> Self {
        let mut files = Self::new(control, io, clock, idle_ms);
        files.port = Some(Box::new(port));
        files
    }

    /// Call only on separate, explicit local authorization for this exact
    /// destination and operation. A server response is never authorization.
    pub fn approve_endpoint(&mut self, route: Route) -> Result<(), Error> {
        self.tick();
        let index = self.current(route.id)?;
        let active = &mut self.active[index];
        if !route.matches(active) {
            return Err(control::Error::WrongTarget.into());
        }
        if self.clock.now_ms() >= route.deadline_ms {
            return Err(control::Error::Stale.into());
        }
        let gate = active.gate()?;
        if !matches!(gate.state, State::Registered) {
            return Err(control::Error::Duplicate.into());
        }
        if route != gate.response()?.route {
            return Err(control::Error::WrongTarget.into());
        }
        gate.state = State::Approved;
        active.progress.status = Status::EndpointApproved;
        Ok(())
    }

    /// Consume the approved backend response even on a failed dial.
    /// No caller supplies response fields or receives a socket or a token.
    pub fn connect_transfer(&mut self, id: ReceiptId) -> Result<(), Error> {
        self.tick();
        let result = self.connect_one(id);
        self.expire_due();
        result
    }

    fn connect_one(&mut self, id: ReceiptId) -> Result<(), Error> {
        let index = self.current(id)?;
        self.revalidate(index)?;
        let port = self.port.as_mut().ok_or(control::Error::Unsupported)?;
        let gate = self.active[index].gate()?;
        if !matches!(gate.state, State::Approved) {
            return Err(control::Error::NotReady.into());
        }
        let route = gate.response()?.route;
        gate.state = State::Spent;
        match port.open(Open {
            proof: &gate.proof,
            route,
        }) {
            Ok(connection) => {
                gate.state = State::Connecting(connection);
                self.active[index].progress.status = Status::Connecting;
            }
            Err(_) => return self.fail_egress(index, Error::Io),
        }
        self.revalidate(index)
    }

    /// Poll at most once. A ready success unlocks [Files::pump]. Late,
    /// redirected or swapped connections never receive a write permit.
    pub fn poll_transfer(&mut self, id: ReceiptId) -> Poll<Result<(), Error>> {
        self.tick();
        let result = self.poll_one(id);
        self.expire_due();
        result
    }

    fn poll_one(&mut self, id: ReceiptId) -> Poll<Result<(), Error>> {
        let index = self.current(id)?;
        self.revalidate(index)?;
        let gate = self.active[index].gate()?;
        let State::Connecting(connection) = &mut gate.state else {
            return Poll::Ready(Err(control::Error::NotReady.into()));
        };
        let result = connection.poll_connected();
        self.revalidate(index)?;
        let (proof, peer) = match result {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(connected)) => connected,
            Poll::Ready(Err(_)) => return Poll::Ready(self.fail_egress(index, Error::Io)),
        };
        let active = &mut self.active[index];
        match active
            .gate()?
            .authorize_socket(proof, peer, self.idle_ms, &self.clock)
        {
            Ok(ready_at) => active.start_data(ready_at, self.idle_ms),
            Err(error) => return Poll::Ready(self.fail_egress(index, error)),
        }
        Poll::Ready(self.revalidate(index))
    }

    fn fail_egress(&mut self, index: usize, error: Error) -> Result<(), Error> {
        self.finish(index, Status::Failed(error));
        Err(error)
    }
}
