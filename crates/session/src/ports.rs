//! Host boundaries for the synchronous session contract. Mock ports never open devices.
use crate::control::{AudioCapture, Command, Context, Error, InitialTree};
use crate::files::ApprovedTransfer;
use crate::transport::{Failure, KeyRequest, SetupToken};
use crate::{ChannelId, RequestId};
use std::num::NonZeroU64;

pub trait Clock {
    fn now_ms(&self) -> u64;
}

/// A one-use binding issued by Control only after the attempt's key lookup.
pub struct Admission<'a> {
    pub(crate) previous: Option<Context>,
    pub(crate) channel: ChannelId,
    pub(crate) issued: Context,
    // Only this synchronous bind can install the tree for the issued context.
    pub(crate) initial: &'a mut InitialTree,
    pub(crate) token: Option<SetupToken>,
    pub(crate) handle: NonZeroU64,
}

impl Admission<'_> {
    pub fn context(&self) -> Context {
        self.issued
    }
}

pub trait Transport {
    /// Scoped adapters verify ownership and synchronized placement before
    /// Control consumes the epoch or attempts to unlock the identity.
    fn check_attempt(
        &mut self,
        _previous: Option<Context>,
        _request: &mut KeyRequest,
        _channel: ChannelId,
    ) -> Result<(), Error> {
        Ok(())
    }
    /// Install the new callback scope before Control can publish Ready.
    /// Ports without callback registration need no handoff.
    fn bind_scope(&mut self, _admission: Admission) -> Result<(), Error> {
        Ok(())
    }

    /// Admission only. The adapter must correlate completion independently.
    fn enqueue(&mut self, command: Command) -> Result<(), Error>;
    /// Only Files can authorize a directed negotiation. Adapters which
    /// enforce consent at the wire boundary reject raw file commands.
    fn enqueue_transfer(&mut self, approved: ApprovedTransfer) -> Result<(), Error> {
        let command = approved.command();
        if approved.into_negotiation().is_some() {
            return Err(Error::Unsupported);
        }
        self.enqueue(command)
    }
    /// Retire only the matching request after its normalized acknowledgement.
    fn complete(&mut self, context: Context, id: RequestId);
    /// Retire matching local work. Server completion and rollback remain unverified.
    fn cancel(&mut self, context: Context, id: RequestId);
    /// Tear down only the connection associated with this context.
    fn disconnect(&mut self, context: Context);
    /// Relinquish this Control's ownership on final close, cancelling any
    /// replacement attempt. A delayed disconnect alone never authorizes this.
    fn cancel_reconnect(&mut self, _owner: Context) {}
    /// Check the bound scope after a closed send or the candidate after
    /// failed admission. A terminal denial requires explicit user action
    /// and a new Control. Reading this flag must preserve the failure event.
    fn terminal_failure(&self, _context: Context) -> bool {
        false
    }
}

pub trait KeyPort {
    /// Resolve an opaque handle for this pair. Never export key material.
    fn unlock(&self, server: NonZeroU64, identity: NonZeroU64) -> Result<NonZeroU64, Error>;

    /// Resolve a handle for a connection attempt. Ports carrying attempt evidence
    /// can enforce the full context. Pair-based ports use the default lookup.
    fn unlock_for_attempt(&self, context: Context) -> Result<NonZeroU64, Error> {
        self.unlock(context.server, context.identity)
    }

    /// Check the verified peer for this setup without accessing local keys.
    /// Pair-based ports alone cannot authorize Driver authentication.
    fn verify_peer(&self, _token: SetupToken) -> Result<(), Failure> {
        Err(Failure::Authentication)
    }

    /// Resolve the registered handle for this verified connection immediately
    /// before authentication and again before admission. Reject stale evidence
    /// before accessing the platform. Never cache the first lookup as the second.
    fn unlock_for_connection(&self, _request: &KeyRequest) -> Result<NonZeroU64, Error> {
        Err(Error::Unverified)
    }
}

pub trait AudioSource {
    /// Bind callbacks and queued frames to this registration's token.
    /// Reject an outdated token before enqueueing any sample.
    /// A partial failure may leave callbacks active until stop_and_purge.
    fn start(&mut self, capture: AudioCapture) -> Result<(), Error>;
    /// Invalidate the device gate before stopping callbacks and purging samples.
    fn stop_and_purge(&mut self);

    /// Report whether the current capture can still transmit.
    /// Sources without a local liveness gate rely on Control's authorization.
    fn capture_is_live(&self) -> bool {
        true
    }

    /// Revoke any receive route synchronously, before calling transport.
    /// Capture-only ports have no playback to stop.
    fn stop_playback(&mut self) {}
}

/// Optional native playout paired with the session's audio port.
pub trait DuplexAudio: AudioSource {
    type Route;
    /// Replace any prior route. Retire all issued endpoints on stop_playback.
    fn start_playback(&mut self) -> Self::Route;
}

/// Synthetic ports for replay and native conformance tests only.
#[cfg(any(test, feature = "fixtures"))]
pub mod mock {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    pub struct FakeClock(u64);
    impl FakeClock {
        pub fn advance(&mut self, millis: u64) {
            self.0 = self.0.saturating_add(millis);
        }
    }
    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.0
        }
    }

    #[derive(Default)]
    pub struct Ids(u64);
    impl Ids {
        pub fn issue(&mut self) -> Option<RequestId> {
            self.0 = self.0.checked_add(1)?;
            NonZeroU64::new(self.0)
        }
    }

    #[derive(Default)]
    pub struct MockTransport {
        pub queued: VecDeque<Command>,
        pub sent: u64,
        pub cancellations: u64,
        pub disconnects: u64,
    }
    impl Transport for MockTransport {
        fn enqueue(&mut self, command: Command) -> Result<(), Error> {
            if self.queued.len() >= 16 {
                return Err(Error::Busy);
            }
            self.queued.push_back(command);
            self.sent += 1;
            Ok(())
        }
        fn complete(&mut self, context: Context, id: RequestId) {
            self.queued
                .retain(|cmd| cmd.context != context || cmd.id != id);
        }
        fn cancel(&mut self, context: Context, id: RequestId) {
            self.complete(context, id);
            self.cancellations += 1;
        }
        fn disconnect(&mut self, context: Context) {
            self.queued.retain(|cmd| cmd.context != context);
            self.disconnects += 1;
        }
    }

    pub struct MockKey {
        pub server: NonZeroU64,
        pub identity: NonZeroU64,
        pub locked: bool,
    }
    impl KeyPort for MockKey {
        #[cfg(test)]
        fn verify_peer(&self, _: SetupToken) -> Result<(), Failure> {
            Ok(())
        }

        #[cfg(test)]
        fn unlock_for_connection(&self, request: &KeyRequest) -> Result<NonZeroU64, Error> {
            self.unlock_for_attempt(request.context())
        }

        fn unlock(&self, server: NonZeroU64, identity: NonZeroU64) -> Result<NonZeroU64, Error> {
            if self.locked || (server, identity) != (self.server, self.identity) {
                Err(Error::KeyUnavailable)
            } else {
                Ok(self.identity)
            }
        }
    }

    #[derive(Default)]
    pub struct MockAudio {
        pub denied: bool,
        active: Option<AudioCapture>,
        samples: VecDeque<i16>,
    }
    impl AudioSource for MockAudio {
        fn start(&mut self, capture: AudioCapture) -> Result<(), Error> {
            self.stop_and_purge();
            if self.denied {
                return Err(Error::MicDenied);
            }
            self.active = Some(capture);
            Ok(())
        }
        fn stop_and_purge(&mut self) {
            self.active = None;
            self.samples.clear();
        }
    }
    impl MockAudio {
        /// Copy once to simulate a callback bound at registration.
        pub fn registration(&self) -> Option<AudioCapture> {
            self.active
        }

        pub fn capture(&mut self, capture: AudioCapture, sample: i16) -> bool {
            if self.active != Some(capture) || self.samples.len() >= 960 {
                return false;
            }
            self.samples.push_back(sample);
            true
        }
        pub(crate) fn take(&mut self, capture: AudioCapture) -> Option<i16> {
            if self.active != Some(capture) {
                return None;
            }
            self.samples.pop_front()
        }
    }
}
