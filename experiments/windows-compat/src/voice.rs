//! Explicitly scoped receive-only Opus voice for the Windows compatibility experiment.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ts6_audio::wire::{self, LocalSlot, OpusFrame, Room, Speech};
use ts6_session::ChannelId;
use ts6_session::{
    control::Control,
    ports::{AudioSource, Clock, Transport},
    roster::{MemberId, Roster},
};
use tsclient_rs::{
    Client, ClientStatus, ClientType, Codec, Event, MAX_VOICE_FRAME_SIZE, ViewStatus, VoiceData,
};
use zeroize::Zeroizing;

const MAX_UID_BYTES: usize = 128;
const QUEUE_CAPACITY: usize = 32;
const MAX_FRAME_AGE: Duration = Duration::from_millis(250);

/// Consent obtained by the coordinator for this exact room, UID and current slot.
pub struct SpeakerConsent<'a> {
    pub slot: NonZeroU16,
    pub uid: &'a str,
    pub session: u64,
    pub revision: u64,
    pub room: ChannelId,
    pub local: LocalSlot,
    pub identities: &'a BTreeMap<String, MemberId>,
    pub deadline: Instant,
}

/// One packet identified by the SDK as Opus Voice. Its owned bytes are zeroized on drop.
pub struct OpusPacket {
    pub slot: NonZeroU16,
    pub sequence: u16,
    pub received_at: Instant,
    bytes: Zeroizing<Vec<u8>>,
}

impl OpusPacket {
    /// SDK observation only. No authenticated PacketOrigin is inferred.
    pub fn speech(&self) -> Result<Speech<'_>, wire::Error> {
        if self.bytes.is_empty() {
            Ok(Speech::End)
        } else {
            OpusFrame::new(&self.bytes).map(Speech::Audio)
        }
    }
}

#[derive(Clone, Copy)]
struct Scope {
    session: u64,
    room: ChannelId,
    local_slot: NonZeroU16,
    view_revision: u64,
    deadline: Instant,
}

impl Scope {
    fn is_current(self, client: &Client) -> bool {
        Instant::now() < self.deadline
            && client.status() == ClientStatus::Connected
            && client.session() == self.session
            && client.client_id() == i32::from(self.local_slot.get())
            && client.channel_id() == self.room.get()
            && client.view_status() == ViewStatus::Live
            && client.view_revision() == self.view_revision
    }
}

struct Speaker {
    slot: NonZeroU16,
    uid: Zeroizing<String>,
}

struct Active {
    scope: Scope,
    speaker: Speaker,
    local: LocalSlot,
    project: wire::Scope,
    started_at: Instant,
    pending: VecDeque<OpusPacket>,
}

impl Active {
    fn new(
        client: &Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        grant: &SpeakerConsent<'_>,
    ) -> Option<Self> {
        let scope = Scope {
            session: grant.session,
            room: grant.room,
            local_slot: grant.local.slot,
            view_revision: grant.revision,
            deadline: grant.deadline,
        };
        if scope.session == 0
            || !scope.is_current(client)
            || grant.slot == grant.local.slot
            || grant.uid.is_empty()
            || grant.uid.len() > MAX_UID_BYTES
            || grant.identities.get(&client.uid()) != Some(&grant.local.member)
            || !matches_speaker(client, grant.room, grant.slot, grant.uid)
        {
            return None;
        }
        let peer = *grant.identities.get(grant.uid)?;
        let view = roster.snapshot(control).ok()?;
        let members = view.membership?;
        if peer == members.local
            || view.channel != grant.room
            || members.members.get(&peer)?.channel != grant.room
        {
            return None;
        }
        let project = Room::current(control, roster, grant.local).ok()?.scope();
        if !scope.is_current(client) {
            return None;
        }
        Some(Self {
            scope,
            project,
            local: grant.local,
            speaker: Speaker {
                slot: grant.slot,
                uid: Zeroizing::new(grant.uid.to_owned()),
            },
            started_at: Instant::now(),
            pending: VecDeque::with_capacity(QUEUE_CAPACITY),
        })
    }

    fn enqueue(&mut self, voice: VoiceData) {
        let Some(slot) = voice_slot(voice.client_id) else {
            return;
        };
        if Instant::now() >= self.scope.deadline
            || voice.session != self.scope.session
            || voice.received_at <= self.started_at
            || !is_recent(voice.received_at)
            || voice.whisper
            || voice.codec != Codec::OpusVoice as i32
            || voice.data.len() > wire::MAX_OPUS_BYTES
            || voice.data.len() > MAX_VOICE_FRAME_SIZE
            || self.speaker.slot != slot
        {
            return;
        }

        if self.pending.len() == QUEUE_CAPACITY {
            drop(self.pending.pop_front());
        }
        self.pending.push_back(OpusPacket {
            slot,
            sequence: voice.seq,
            received_at: voice.received_at,
            bytes: Zeroizing::new(voice.data.to_vec()),
        });
    }
}

fn voice_slot(client_id: i32) -> Option<NonZeroU16> {
    NonZeroU16::new(u16::try_from(client_id).ok()?)
}

fn matches_speaker(client: &Client, room: ChannelId, slot: NonZeroU16, uid: &str) -> bool {
    let id = i32::from(slot.get());
    client.client(id).is_some_and(|row| {
        row.id == id
            && row.r#type == ClientType::Voice as i32
            && row.channel_id == room.get()
            && row.uid.as_deref() == Some(uid)
    })
}

fn is_recent(received_at: Instant) -> bool {
    Instant::now()
        .checked_duration_since(received_at)
        .is_some_and(|age| age <= MAX_FRAME_AGE)
}

// The SDK callback and the consumer may both go idle. Use one independent
// deadline per bridge, including when its Tokio runtime is not being polled.
struct Expiry {
    wake: std::sync::mpsc::Sender<()>,
    timer: Option<std::thread::JoinHandle<()>>,
}

impl Expiry {
    fn start<T: Send + 'static>(state: &Arc<Mutex<Option<T>>>, deadline: Instant) -> Option<Self> {
        let (wake, rx) = std::sync::mpsc::channel();
        let state = Arc::downgrade(state);
        let timer = std::thread::Builder::new()
            .name("voice-expiry".into())
            .spawn(move || {
                let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                if let Some(state) = state.upgrade() {
                    *state.lock().unwrap_or_else(PoisonError::into_inner) = None;
                }
            })
            .ok()?;
        Some(Self {
            wake,
            timer: Some(timer),
        })
    }
}
impl Drop for Expiry {
    fn drop(&mut self) {
        let _ = self.wake.send(());
        if let Some(timer) = self.timer.take() {
            let _ = timer.join();
        }
    }
}

/// Register once per SDK client. Revoke explicitly on withdrawal or scope loss.
/// The retained SDK callback holds only a weak reference to this grant.
pub struct VoiceBridge<'client> {
    client: &'client Client,
    state: Arc<Mutex<Option<Active>>>,
    _expiry: Expiry,
}

impl<'client> VoiceBridge<'client> {
    /// Register the callback after validating explicit consent against a live view.
    pub fn start(
        client: &'client Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        grant: &SpeakerConsent<'_>,
    ) -> Option<Self> {
        let active = Active::new(client, control, roster, grant)?;
        let state = Arc::new(Mutex::new(Some(active)));
        let expiry = Expiry::start(&state, grant.deadline)?;
        let weak_state = Arc::downgrade(&state);
        client.on_voice_data(Arc::new(move |event| {
            let Event::VoiceData(voice) = event else {
                return;
            };
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            let Ok(mut guard) = state.try_lock() else {
                return;
            };
            if guard
                .as_ref()
                .is_some_and(|a| Instant::now() >= a.scope.deadline)
            {
                *guard = None;
                return;
            }
            if let Some(active) = guard.as_mut() {
                active.enqueue(voice);
            }
        }));
        Some(Self {
            client,
            state,
            _expiry: expiry,
        })
    }

    /// Synchronously clear consent and buffered audio. Call before moving rooms,
    /// closing the connection or processing a withdrawal.
    pub fn revoke(&self) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Poll one SDK observation. Any observed SDK view change revokes the grant,
    /// including unrelated roster updates. Authorization ends at delivery.
    pub fn try_recv(
        &self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
    ) -> Option<OpusPacket> {
        let mut state = self.state.try_lock().ok()?;
        let active = state.as_mut()?;
        if !active.scope.is_current(self.client)
            || Room::current(control, roster, active.local)
                .map(|r| r.scope())
                .ok()
                != Some(active.project)
        {
            *state = None;
            return None;
        }

        while let Some(packet) = active.pending.pop_front() {
            if !is_recent(packet.received_at) {
                continue;
            }
            let speaker = &active.speaker;
            if !matches_speaker(
                self.client,
                active.scope.room,
                packet.slot,
                speaker.uid.as_str(),
            ) || !active.scope.is_current(self.client)
            {
                *state = None;
                return None;
            }
            if is_recent(packet.received_at) {
                return Some(packet);
            }
        }
        None
    }
}

impl Drop for VoiceBridge<'_> {
    fn drop(&mut self) {
        self.revoke();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_deadline_drops_queue_without_polling_or_another_callback() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let state = Arc::new(Mutex::new(Some(tx)));
        let _expiry = Expiry::start(&state, Instant::now() + Duration::from_millis(10)).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(state.lock().unwrap().is_none());
    }
    #[test]
    fn preserve_end_and_limit_speech_before_decoder() {
        let mut packet = OpusPacket {
            slot: NonZeroU16::MIN,
            sequence: 0,
            received_at: Instant::now(),
            bytes: Zeroizing::new(Vec::new()),
        };
        assert_eq!(packet.speech(), Ok(Speech::End));
        packet.bytes.resize(wire::MAX_OPUS_BYTES + 1, 0);
        assert_eq!(packet.speech(), Err(wire::Error::Oversized));
    }
}
