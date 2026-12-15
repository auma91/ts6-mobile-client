//! Nonshipping channel text for one externally admitted, settled placement.
//! This module cannot authenticate a peer or turn opening material into a session.

use crate::login::Continuation;
use std::{
    cell::{Cell, RefCell},
    io,
    net::SocketAddr,
    num::{NonZeroU32, NonZeroU64},
    rc::{Rc, Weak},
    time::Duration,
};
use ts6_command_frames::{
    acks::CommandsWithAcks,
    established::{self, Binding, Established, Port, Submission},
    Plaintext,
};
#[cfg(test)]
use ts6_session::control::Outcome;
use ts6_session::{
    chat::{
        wire::{
            self,
            outcome::{AuthenticatedOutcome, ChannelTextRequest, CommandOutcomes},
            AuthenticatedNotification, ChannelRoute, RosterChannelNotification,
        },
        Chat, Payloads, Scope,
    },
    control::{Command, Context, Control, Error},
    ports::{AudioSource, Clock, Transport},
    roster::{Roster, Stamp},
    transport::{welcome::Welcome, Authentication, Frame, SetupToken},
    ChannelId,
};

mod closing;
pub use closing::Closing;

/// Keep on the original Backend connection from authenticate through bind_context.
/// The token is a callback discriminator. Admission must be established independently.
pub struct Registration {
    setup: SetupToken,
    candidate: Context,
    binding: Binding,
    outcomes: CommandOutcomes,
}

impl Registration {
    pub fn new(auth: &Authentication, binding: Binding) -> Result<Self, Error> {
        if binding.epoch != auth.context().epoch.get() {
            return Err(Error::Stale);
        }
        Ok(Self {
            setup: auth.token(),
            candidate: auth.context(),
            binding,
            outcomes: CommandOutcomes::new(auth.token()),
        })
    }

    /// Share the setup's allocator even with commands preceding chat.
    pub fn reserve_code(&mut self) -> Result<NonZeroU32, Error> {
        self.outcomes.reserve_code()
    }

    /// After successful admission, supply the exact bind_context registration,
    /// fresh established framing positions and the last consumed wire sequence.
    pub fn open<P: ChannelPort>(
        mut self,
        issued: Context,
        last_sequence: NonZeroU64,
        payloads: Payloads,
        frames: CommandsWithAcks,
        deadline: Duration,
        port: P,
    ) -> Result<Channel<P>, established::Error> {
        let state = Rc::new(IoState::default());
        let (checked, route) = self.checked(issued, port, &state, None)?;
        let wire = Established::new(frames, self.binding, deadline, checked)?;
        Ok(self.channel(wire, route, state, last_sequence, payloads))
    }

    /// Consume the original login on the same Backend connection. Before
    /// finishing login, drive [crate::login::Login::step] until
    /// [crate::login::Login::settled] confirms the last clientinit receipt.
    /// After independent admission, publish the settled [Route] and supply
    /// the exact `bind_context` value. Failure retires both owners without I/O.
    /// Publish any admitted member view before pumping the channel. Drop the
    /// channel on an intervening gap to revoke the unpublished witness.
    pub fn continue_login<P: ChannelPort>(
        mut self,
        issued: Context,
        payloads: Payloads,
        login: Continuation<P>,
    ) -> Result<Channel<P>, established::Error> {
        let (transport, welcome, last_sequence) =
            login.into_channel_parts(self.setup, self.binding)?;
        let state = Rc::new(IoState::default());
        let (wire, route) = transport.wrap_port(self.binding, |port| {
            self.checked(issued, port, &state, Some(welcome))
        })?;
        Ok(self.channel(wire, route, state, last_sequence, payloads))
    }

    fn checked<P: ChannelPort>(
        &mut self,
        issued: Context,
        mut port: P,
        state: &Rc<IoState>,
        welcome: Option<Welcome>,
    ) -> Result<(Checked<P>, Route), established::Error> {
        let route = port.route().ok_or(established::Error::Cancelled)?;
        if route.setup != self.setup
            || route.context != issued
            || issued == self.candidate
            || Context::new(issued.server, issued.identity, issued.epoch) != self.candidate
        {
            return Err(established::Error::Stale);
        }
        self.outcomes
            .bind_context(issued)
            .map_err(|_| established::Error::Stale)?;
        port.install_guard(ChannelGuard {
            state: state.clone(),
            route,
        });
        let checked = Checked {
            port,
            route,
            state: state.clone(),
            _welcome: welcome,
        };
        Ok((checked, route))
    }

    fn channel<P>(
        self,
        wire: Established<Checked<P>>,
        route: Route,
        state: Rc<IoState>,
        last_sequence: NonZeroU64,
        payloads: Payloads,
    ) -> Channel<P> {
        Channel {
            wire: Some(wire),
            binding: self.binding,
            route,
            state,
            last_sequence,
            payloads,
            outcomes: self.outcomes,
            blocked: false,
            flight: false,
        }
    }
}

/// Publish a fresh sample after every placement or membership change.
/// Scope equality also detects leaving and returning to the same channel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Route {
    setup: SetupToken,
    context: Context,
    room: ChannelId,
    scope: Scope,
    can_send: bool,
}

impl Route {
    pub(crate) fn belongs_to(self, setup: SetupToken) -> bool {
        self.setup == setup
    }

    pub fn capture<T: Transport, A: AudioSource, C: Clock>(
        setup: SetupToken,
        chat: &mut Chat,
        control: &Control<T, A, C>,
    ) -> Option<Self> {
        Some(Self::from_projection(
            setup,
            ChannelRoute::capture(chat, control)?,
        ))
    }

    /// Use the original connection's setup token with the serialized owner's
    /// sample. For a native Session, capture it between Session operations.
    pub fn from_projection(setup: SetupToken, route: ChannelRoute) -> Self {
        Self {
            setup,
            context: route.context(),
            room: route.channel(),
            scope: route.scope(),
            can_send: route.can_send(),
        }
    }

    // Losing send permission does not invalidate the incoming chat feed.
    pub(crate) fn same_placement(self, other: Self) -> bool {
        self.setup == other.setup
            && self.context == other.context
            && self.room == other.room
            && self.scope == other.scope
    }
}

/// Original metadata of a completing datagram. Chat has its own dense sequence.
/// Only advance that feed for chat events, including rejected notifications.
#[derive(Clone, Copy)]
pub struct Ingress {
    pub route: Route,
    pub sequence: NonZeroU64,
    pub chat_sequence: NonZeroU64,
    pub stamp: Option<Stamp>,
}

pub trait ChannelPort: Port {
    /// Ports that run callbacks inside send_to must retain this guard and
    /// check it after the callbacks, immediately before the write.
    fn install_guard(&mut self, _guard: ChannelGuard) {}

    /// Sample independently of queued input. None retires this placement.
    /// This can run synchronously during Session submission. Read a sample
    /// published outside that operation to avoid reentering the Session lock.
    fn route(&mut self) -> Option<Route>;
    /// Required for every successful recv_from. Never retag a queue.
    fn ingress(&mut self) -> Option<Ingress>;
}

#[derive(Default)]
struct IoState {
    ingress: Cell<Option<Ingress>>,
    remaining: Cell<usize>,
    pending: RefCell<Weak<ChannelTextRequest>>,
    quit_deadline: Cell<Option<Duration>>,
}

/// Read-only access to the serialized owner's final write checks. Holding
/// this guard never keeps the request alive.
pub struct ChannelGuard {
    state: Rc<IoState>,
    route: Route,
}

impl ChannelGuard {
    pub fn quit_deadline(&self) -> Option<Duration> {
        self.state.quit_deadline.get()
    }

    pub fn check(&self, live: Route, now: Duration, command: bool) -> io::Result<()> {
        if !live.same_placement(self.route) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if let Some(deadline) = self.quit_deadline() {
            if now >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if command && self.state.remaining.get() == 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        } else if command && (!live.can_send || !self.state.request_live()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

impl IoState {
    fn request_live(&self) -> bool {
        self.pending.borrow().strong_count() != 0
    }

    fn completed(&self, last: &mut NonZeroU64) -> Result<Ingress, established::Error> {
        let origin = self.ingress.take().ok_or(established::Error::Stale)?;
        if origin.sequence <= *last {
            return Err(established::Error::Stale);
        }
        *last = origin.sequence;
        Ok(origin)
    }
}

struct Checked<P> {
    port: P,
    route: Route,
    state: Rc<IoState>,
    // Dropping the decoder revokes the original membership witness.
    _welcome: Option<Welcome>,
}

const HEADER: usize = 13; // 8-byte tag and 5-byte client header

pub(crate) fn is_command(bytes: &[u8]) -> io::Result<bool> {
    match bytes.get(HEADER - 1) {
        Some(0x22 | 0x32) => Ok(true),
        Some(0x06) => Ok(false),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

impl<P: ChannelPort> Port for Checked<P> {
    fn sample(&mut self) -> Option<(Binding, Duration)> {
        let (binding, before) = self.port.sample()?;
        let live = self.port.route()?;
        let (current, now) = self.port.sample()?;
        (live.same_placement(self.route) && current == binding && now >= before)
            .then_some((current, now))
    }

    fn recv_from(&mut self, buf: &mut [u8], cutoff: Duration) -> io::Result<(usize, SocketAddr)> {
        let closing = self.state.quit_deadline.get().is_some();
        let written = self.state.remaining.get() == 0;
        let result = match self.port.recv_from(buf, cutoff) {
            // WouldBlock runs Established's command scheduler. Yield instead
            // after the one quit write, even when a retry would be due.
            Err(e) if closing && written && e.kind() == io::ErrorKind::WouldBlock => {
                return Err(io::ErrorKind::Interrupted.into());
            }
            result => result?,
        };
        // Established can hold plaintext across blocked ACK writes. There is
        // no intervening receive, so keep the original metadata beside it.
        let origin = self.port.ingress().ok_or(io::ErrorKind::InvalidData)?;
        if closing && !written {
            // Queued input might be an early response or a placement change.
            return Err(io::ErrorKind::InvalidData.into());
        }
        if !origin.route.same_placement(self.route) {
            // Discard obsolete queued input before it can consume a position
            // or elicit an ACK. Interrupted yields a turn without sending.
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.state.ingress.set(Some(origin));
        Ok(result)
    }

    fn send_to(&mut self, bytes: &[u8], peer: SocketAddr, cutoff: Duration) -> io::Result<usize> {
        let command = is_command(bytes)?;
        if command && self.state.quit_deadline.get().is_some() {
            // Only the single, still-unwritten disconnect can pass this gate.
            let remaining = self.state.remaining.get();
            if remaining == 0 || bytes[HEADER - 1] != 0x22 || bytes.len() != HEADER + remaining {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        } else if command {
            // Completion and cancellation both drop Request. A late receipt may
            // drain the batch, but neither path authorizes another Command write.
            let live = self.port.route().ok_or(io::ErrorKind::PermissionDenied)?;
            if !live.same_placement(self.route) || !live.can_send || !self.state.request_live() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let n = self.port.send_to(bytes, peer, cutoff)?;
        // Established writes every fragment in order before retrying any.
        // A guessed return_code in queued input cannot confirm an unsent tail.
        if command && n == bytes.len() {
            let remaining = &self.state.remaining;
            remaining.set(remaining.get().saturating_sub(n - HEADER));
        }
        Ok(n)
    }
}

/// Retain as Backend::Request. Drop cancels correlation and prevents any
/// outstanding unconfirmed batch from being written again.
#[must_use]
pub struct Request(Rc<ChannelTextRequest>);

pub struct Channel<P> {
    wire: Option<Established<Checked<P>>>,
    binding: Binding,
    route: Route,
    state: Rc<IoState>,
    last_sequence: NonZeroU64,
    payloads: Payloads,
    outcomes: CommandOutcomes,
    blocked: bool,
    flight: bool,
}

pub enum Step {
    IdleUntil(Duration),
    BlockedUntil(Duration),
    Progress,
    Outcome(Frame),
    Notification(Notification),
    /// A malformed, unmatched, premature or cancelled command result.
    Ignored(NonZeroU64),
}

/// Move as one unit to the serialized projection owner after releasing the Driver borrow.
pub struct Notification {
    origin: Ingress,
    body: Plaintext,
}

impl Notification {
    pub fn sequence(&self) -> NonZeroU64 {
        self.origin.sequence
    }

    /// Borrow the original ingress evidence for `Session::receive_roster_channel_text`
    /// after releasing the Driver borrow.
    pub fn as_roster_channel_notification(&self) -> RosterChannelNotification<'_> {
        let notification = AuthenticatedNotification {
            context: self.origin.route.context,
            scope: self.origin.route.scope,
            sequence: self.origin.chat_sequence,
            bytes: self.body.as_bytes(),
        };
        RosterChannelNotification::at_ingress(notification, self.origin.stamp)
    }

    pub fn receive<T: Transport, A: AudioSource, C: Clock>(
        self,
        chat: &mut Chat,
        control: &Control<T, A, C>,
        roster: &mut Roster,
    ) -> Result<(), wire::Error> {
        wire::receive_roster_channel_text(
            chat,
            control,
            roster,
            self.as_roster_channel_notification(),
        )
    }
}

impl<P: ChannelPort> Channel<P> {
    /// Synchronous Backend::send. Supply the live placement before taking the
    /// draft. Established samples it again around sealing and every I/O.
    pub fn send(&mut self, command: Command, live: Option<Route>) -> Result<Request, Error> {
        let Some(live) = live.filter(|route| route.same_placement(self.route)) else {
            self.wire = None;
            return Err(Error::Closed);
        };
        if self.wire.is_none() {
            return Err(Error::Closed);
        }
        if !live.can_send {
            return Err(Error::Denied);
        }
        if self.flight || self.blocked || self.state.request_live() {
            return Err(Error::Busy);
        }
        let request = self.outcomes.write_channel_text(
            &self.payloads,
            command,
            Some(self.route.room),
            |bytes| {
                let mut wire = self.wire.take().ok_or(Error::Closed)?;
                if wire.submit(self.binding, bytes) != Ok(Submission::Queued) {
                    return Err(Error::Closed);
                }
                self.state.remaining.set(bytes.len());
                self.wire = Some(wire);
                Ok(())
            },
        )?;
        let request = Request(Rc::new(request));
        self.state.pending.replace(Rc::downgrade(&request.0));
        self.flight = true;
        Ok(request)
    }

    /// One bounded turn. Every error retires this owner. Drop on teardown.
    pub fn step(&mut self) -> Result<Step, established::Error> {
        use established::{Error, Step as Wire};
        let mut wire = self.wire.take().ok_or(Error::Closed)?;
        if self.state.remaining.get() != 0 && !self.state.request_live() {
            // Sealed positions cannot be skipped or reused after cancellation.
            return Err(Error::Cancelled);
        }
        let step = wire.step(self.binding)?;
        self.blocked = matches!(step, Wire::BlockedUntil(_));
        let result = match step {
            Wire::IdleUntil(t) => Step::IdleUntil(t),
            Wire::BlockedUntil(t) => Step::BlockedUntil(t),
            Wire::Progress => Step::Progress,
            Wire::Receipt { batch_complete, .. } => {
                self.flight = !batch_complete;
                Step::Progress
            }
            Wire::Command(body) => self.dispatch(body)?,
        };
        self.wire = Some(wire);
        Ok(result)
    }

    fn dispatch(&mut self, body: Plaintext) -> Result<Step, established::Error> {
        let origin = self.state.completed(&mut self.last_sequence)?;
        let bytes = body.as_bytes();
        match bytes.split(|&b| b == b' ').next() {
            Some(b"notifytextmessage") => Ok(Step::Notification(Notification { origin, body })),
            Some(b"error") => {
                if self.state.remaining.get() == 0 {
                    let event = AuthenticatedOutcome {
                        setup: origin.route.setup,
                        context: origin.route.context,
                        sequence: origin.sequence,
                        bytes,
                    };
                    if let Ok(Some(frame)) = self.outcomes.receive(event) {
                        return Ok(Step::Outcome(frame));
                    }
                }
                Ok(Step::Ignored(origin.sequence))
            }
            // Unknown commands could revoke placement. Never continue sending blind.
            _ => Err(established::Error::Framing),
        }
    }
}

#[cfg(test)]
mod tests;
