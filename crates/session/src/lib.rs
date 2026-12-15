//! Portable, offline session contract. One instance per server and identity.
//! The native host must also close capture immediately on OS revocation.

#![forbid(unsafe_code)]

use std::num::NonZeroU64;

pub mod chat;
pub mod control;
pub mod files;
pub mod ports;
pub mod roster;
pub mod transport;

pub const SCHEMA: u32 = 1;
pub type ChannelId = NonZeroU64;
pub type RequestId = NonZeroU64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Share {
    #[default]
    Off,
    Choosing(RequestId),
    Live,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub epoch: u64,
    pub revision: u64,
    pub channel: Option<ChannelId>,
    pub pending_move: Option<(RequestId, ChannelId)>,
    pub microphone_open: bool,
    pub can_share: bool,
    pub share: Share,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    // The coordinator supplies a strictly increasing epoch after synchronization.
    Ready(ChannelId),
    Disconnected,
    RequestMove(RequestId, ChannelId),
    MoveResult(RequestId, bool),
    ServerMoved(ChannelId),
    // Only emit after explicit user intent and permission checks.
    OpenMicrophone,
    Mute,
    ShareAvailable(bool),
    ChooseSource(RequestId),
    // The native picker and negotiated media path must both succeed.
    BroadcastResult(RequestId, bool),
    StopShare,
    Interrupted,
}

#[derive(Debug, Default)]
pub struct Session {
    state: Snapshot,
    last_request: u64,
}

impl Session {
    pub fn snapshot(&self) -> Snapshot {
        self.state
    }

    /// Apply serialized inputs. Stale, denied locally and duplicate inputs
    /// leave the snapshot unchanged. Revisions span reconnects.
    pub fn apply(&mut self, epoch: u64, event: Event) -> Snapshot {
        use Event::*;
        let before = self.state;
        let mut next = before;

        if let Ready(channel) = event {
            if epoch <= before.epoch {
                return before;
            }
            next = Snapshot {
                epoch,
                channel: Some(channel),
                ..Snapshot::default()
            };
            self.last_request = 0;
        } else if epoch != before.epoch || before.channel.is_none() {
            return before;
        } else {
            match event {
                Disconnected => {
                    next = Snapshot {
                        epoch,
                        ..Snapshot::default()
                    };
                }
                RequestMove(id, target)
                    if before.pending_move.is_none()
                        && before.channel != Some(target)
                        && id.get() > self.last_request =>
                {
                    self.last_request = id.get();
                    next.pending_move = Some((id, target));
                    next.silence();
                }
                MoveResult(id, accepted) => {
                    if let Some((pending, target)) = before.pending_move {
                        if pending == id {
                            next.pending_move = None;
                            if accepted {
                                next.enter(target);
                            }
                        }
                    }
                }
                ServerMoved(channel) if before.channel != Some(channel) => next.enter(channel),
                OpenMicrophone if before.pending_move.is_none() => next.microphone_open = true,
                Mute => next.microphone_open = false,
                ShareAvailable(allowed) => {
                    next.can_share = allowed;
                    if !allowed {
                        next.share = Share::Off;
                    }
                }
                ChooseSource(id)
                    if before.pending_move.is_none()
                        && before.can_share
                        && before.share == Share::Off
                        && id.get() > self.last_request =>
                {
                    self.last_request = id.get();
                    next.share = Share::Choosing(id);
                }
                BroadcastResult(id, ok) if before.share == Share::Choosing(id) => {
                    next.share = if ok { Share::Live } else { Share::Off };
                }
                StopShare => next.share = Share::Off,
                Interrupted => next.silence(),
                _ => {}
            }
        }
        if next != before {
            next.revision = before.revision + 1;
            self.state = next;
        }
        self.state
    }
}

impl Snapshot {
    fn silence(&mut self) {
        self.microphone_open = false;
        self.share = Share::Off;
    }

    fn enter(&mut self, channel: ChannelId) {
        self.silence();
        self.channel = Some(channel);
        self.pending_move = None;
        self.can_share = false;
    }
}
