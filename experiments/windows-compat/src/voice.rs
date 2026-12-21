//! Explicitly scoped SDK Opus observations and generated lab speech.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
#[cfg(windows)]
use ts6_audio::wire::Room;
use ts6_audio::wire::{self, LocalSlot, OpusFrame, Speech};
use ts6_bindings::Session;
use ts6_session::ChannelId;
#[cfg(windows)]
use ts6_session::{control::Control, roster::Roster};
use ts6_session::{
    ports::{AudioSource, Clock, Transport},
    roster::{Member, MemberId},
};
use tsclient_rs::{
    Client, ClientInfo, ClientStatus, ClientType, Codec, Event, MAX_VOICE_FRAME_SIZE, ViewStatus,
    VoiceData,
};
use zeroize::Zeroizing;

#[cfg(feature = "lab-speech")]
pub mod duplex;
#[cfg(feature = "lab-speech")]
mod port;
#[cfg(feature = "lab-speech")]
pub mod prepare;
#[cfg(feature = "lab-speech")]
mod receive;
#[cfg(feature = "lab-speech")]
mod send;
#[cfg(feature = "lab-speech")]
mod session;
#[cfg(feature = "lab-speech")]
pub use port::{
    VOICE_INCOMING_CAPACITY, VoicePcm, VoicePort, VoicePortError, VoicePump, VoiceSignals,
    voice_port,
};
#[cfg(feature = "lab-speech")]
pub use send::{
    CaptureRevocation, GeneratedPtt, NativeSpeechSender, PairedSpeechConsent, SpeechSendError,
};
#[cfg(feature = "lab-speech")]
pub use session::{SpeechIo, SpeechSessionError, SpeechSessionGrant, run_speech};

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
        client.status() == ClientStatus::Connected
            && client.session() == self.session
            && client.client_id() == i32::from(self.local_slot.get())
            && client.channel_id() == self.room.get()
            && client.view_status() == ViewStatus::Live
            && client.view_revision() == self.view_revision
            && Instant::now() < self.deadline
    }
}

struct Speaker {
    // The send path also rechecks the exact audience in the Rust roster.
    #[cfg(any(windows, feature = "lab-speech"))]
    member: MemberId,
    slot: NonZeroU16,
    uid: Zeroizing<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Channel voice from the consented speaker.
    Channel,
    /// Whisper voice from the consented speaker in an exact two-client room.
    Whisper,
}

impl Route {
    fn accepts(
        self,
        whisper: bool,
        client_id: i32,
        slot: NonZeroU16,
    ) -> Result<bool, ObservationError> {
        let from_speaker = client_id == i32::from(slot.get());
        match self {
            Self::Channel => Ok(!whisper && from_speaker),
            Self::Whisper if whisper && from_speaker => Ok(true),
            Self::Whisper => Err(ObservationError::Dropped),
        }
    }
}

struct Active {
    native_sequence: Option<NativeSequence>,
    scope: Scope,
    speaker: Speaker,
    local: LocalSlot,
    local_uid: Zeroizing<String>,
    route: Route,
    project: wire::Scope,
    started_at: Instant,
    pending: VecDeque<OpusPacket>,
}

// This observation path has no reorder buffer. Accept only forward progress
// in the current 16-bit sequence space, including wrap from MAX to zero.
#[derive(Default)]
struct NativeSequence(Option<u16>);

impl NativeSequence {
    fn observe(&mut self, next: u16) -> Result<(), ObservationError> {
        if let Some(last) = self.0
            && !matches!(next.wrapping_sub(last), 1..=0x7fff)
        {
            return Err(ObservationError::Dropped);
        }
        self.0 = Some(next);
        Ok(())
    }
}

impl Active {
    fn new(
        client: &Client,
        grant: &SpeakerConsent<'_>,
        route: Route,
        project: impl FnOnce(MemberId) -> Option<wire::Scope>,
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
        {
            return None;
        }
        let local_uid = Zeroizing::new(client.uid());
        let peer = *grant.identities.get(grant.uid)?;
        if local_uid.is_empty()
            || grant.identities.get(local_uid.as_str()) != Some(&grant.local.member)
            || !sdk_speaker_matches(
                client,
                scope,
                route,
                local_uid.as_str(),
                (grant.slot, grant.uid),
            )
        {
            return None;
        }
        let project = project(peer)?;
        if !scope.is_current(client) {
            return None;
        }
        Some(Self {
            native_sequence: None,
            scope,
            project,
            local: grant.local,
            local_uid,
            route,
            speaker: Speaker {
                #[cfg(any(windows, feature = "lab-speech"))]
                member: peer,
                slot: grant.slot,
                uid: Zeroizing::new(grant.uid.to_owned()),
            },
            started_at: Instant::now(),
            pending: VecDeque::with_capacity(QUEUE_CAPACITY),
        })
    }

    fn sdk_members_match(&self, client: &Client) -> bool {
        (self.route == Route::Channel || client.uid() == self.local_uid.as_str())
            && sdk_speaker_matches(
                client,
                self.scope,
                self.route,
                self.local_uid.as_str(),
                (self.speaker.slot, self.speaker.uid.as_str()),
            )
    }

    fn sdk_listener_matches(&self, client: &Client) -> bool {
        client.uid() == self.local_uid.as_str()
            && client.self_client().is_some_and(|row| {
                row.id == i32::from(self.local.slot.get())
                    && row.channel_id == self.scope.room.get()
                    && row.r#type == ClientType::Voice as i32
                    && row.output_muted == Some(false)
                    && row
                        .uid
                        .as_deref()
                        .is_none_or(|uid| uid == self.local_uid.as_str())
            })
    }

    fn enqueue(&mut self, voice: VoiceData) -> Result<(), ObservationError> {
        let slot = self.speaker.slot;
        if !self.route.accepts(voice.whisper, voice.client_id, slot)? {
            return Ok(());
        }
        if voice.session != self.scope.session
            || voice.received_at <= self.started_at
            || !is_recent(voice.received_at)
            || voice.codec != Codec::OpusVoice as i32
            || voice.data.len() > wire::MAX_OPUS_BYTES
            || voice.data.len() > MAX_VOICE_FRAME_SIZE
            || self.pending.len() == QUEUE_CAPACITY
        {
            return Err(ObservationError::Dropped);
        }
        if let Some(sequence) = &mut self.native_sequence {
            sequence.observe(voice.seq)?;
        }
        self.pending.push_back(OpusPacket {
            slot,
            sequence: voice.seq,
            received_at: voice.received_at,
            bytes: Zeroizing::new(voice.data.to_vec()),
        });
        Ok(())
    }
}

fn sdk_speaker_matches(
    client: &Client,
    scope: Scope,
    route: Route,
    local_uid: &str,
    speaker: (NonZeroU16, &str),
) -> bool {
    match route {
        Route::Channel => client
            .client(i32::from(speaker.0.get()))
            .is_some_and(|row| matches_client(&row, scope.room, speaker.0, speaker.1)),
        Route::Whisper => matches_pair(
            &client.clients_in(scope.room.get()),
            scope.room,
            [(scope.local_slot, local_uid), speaker],
        ),
    }
}

fn matches_client(row: &ClientInfo, room: ChannelId, slot: NonZeroU16, uid: &str) -> bool {
    let id = i32::from(slot.get());
    row.id == id
        && row.r#type == ClientType::Voice as i32
        && row.channel_id == room.get()
        && row.uid.as_deref() == Some(uid)
}

fn project_members<'a>(
    members: impl Iterator<Item = &'a Member> + Clone,
    room: ChannelId,
    local: MemberId,
    peer: MemberId,
    exact_pair: bool,
) -> bool {
    let in_room = members.filter(|row| row.channel == room);
    local != peer
        && [local, peer]
            .into_iter()
            .all(|id| in_room.clone().any(|row| row.id == id))
        && (!exact_pair || in_room.count() == 2)
}

fn matches_pair(
    rows: &[ClientInfo],
    room: ChannelId,
    [local, speaker]: [(NonZeroU16, &str); 2],
) -> bool {
    rows.len() == 2
        && local.0 != speaker.0
        && local.1 != speaker.1
        && !local.1.is_empty()
        && !speaker.1.is_empty()
        && rows.iter().any(|row| {
            matches_client(row, room, local.0, local.1) && row.output_muted == Some(false)
        })
        && rows.iter().any(|row| {
            matches_client(row, room, speaker.0, speaker.1) && row.input_muted == Some(false)
        })
}

fn is_recent(received_at: Instant) -> bool {
    Instant::now()
        .checked_duration_since(received_at)
        .is_some_and(|age| age <= MAX_FRAME_AGE)
}

/// A checked poll could not establish a current SDK observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationError {
    /// The grant was revoked, expired, or no longer matches the current scope.
    Invalidated,
    /// The poll could not acquire the observer lock.
    Contended,
    /// The bridge detected a local discard or could not inspect a callback.
    Dropped,
}

struct Observation<T> {
    gate: Arc<PairGate>,
    active: Mutex<Option<T>>,
    committing: AtomicUsize,
    dropped: AtomicBool,
}

impl<T> Observation<T> {
    fn new(active: T, gate: Arc<PairGate>) -> Self {
        Self {
            gate,
            active: Mutex::new(Some(active)),
            committing: AtomicUsize::new(0),
            dropped: AtomicBool::new(false),
        }
    }

    fn invalidate(&self) {
        self.gate.revoke();
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn try_observe(&self) -> Option<MutexGuard<'_, Option<T>>> {
        // Cover the interval between failing try_lock and publishing the loss.
        self.committing.fetch_add(1, Ordering::AcqRel);
        let guard = self.active.try_lock();
        if guard.is_err() {
            self.dropped.store(true, Ordering::Release);
        }
        self.committing.fetch_sub(1, Ordering::AcqRel);
        let mut active = guard.ok()?;
        if self.dropped.load(Ordering::Acquire) {
            *active = None;
            return None;
        }
        Some(active)
    }

    fn poll<R>(
        &self,
        read: impl FnOnce(&mut T) -> Result<R, ObservationError>,
    ) -> Result<R, ObservationError> {
        // Cover the read itself so a concurrent handoff cannot pass between
        // detecting a stale packet and publishing the loss to the other peer.
        let mut result = Err(ObservationError::Dropped);
        self.gate.record(|| {
            result = self.poll_inner(read);
            result.is_ok()
        });
        result
    }

    fn poll_inner<R>(
        &self,
        read: impl FnOnce(&mut T) -> Result<R, ObservationError>,
    ) -> Result<R, ObservationError> {
        let mut active = self
            .active
            .try_lock()
            .map_err(|_| ObservationError::Contended)?;
        let result = active
            .as_mut()
            .ok_or(ObservationError::Invalidated)
            .and_then(read);
        if result.is_err() {
            *active = None;
        }
        drop(active);
        // After releasing the mutex, no new callback can lose a packet to
        // this poll. An unresolved admission makes this observation unusable.
        if self.committing.load(Ordering::Acquire) != 0 {
            self.dropped.store(true, Ordering::Release);
        }
        if self.dropped.load(Ordering::Acquire) {
            if let Ok(mut active) = self.active.try_lock() {
                *active = None;
            }
            return Err(ObservationError::Dropped);
        }
        result
    }
}

// The SDK callback and the consumer may both go idle. Use one independent
// deadline per bridge, including when its Tokio runtime is not being polled.
struct Expiry {
    wake: std::sync::mpsc::Sender<()>,
    timer: Option<std::thread::JoinHandle<()>>,
}

impl Expiry {
    fn start<T: Send + 'static>(state: &Arc<Observation<T>>, deadline: Instant) -> Option<Self> {
        let (wake, rx) = std::sync::mpsc::channel();
        let state = Arc::downgrade(state);
        let timer = std::thread::Builder::new()
            .name("voice-expiry".into())
            .spawn(move || {
                let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                if let Some(state) = state.upgrade() {
                    state.invalidate();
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

/// One admission point for both SDK callbacks, late traffic, permission
/// withdrawal and one reentry. The low four bits are sticky. The upper
/// bits count callbacks inspecting a queue. Never lock across SDK calls.
#[derive(Default)]
pub struct PairGate(
    AtomicUsize,
    #[cfg(feature = "lab-speech")] std::sync::OnceLock<()>,
);

impl PairGate {
    const REVOKED: usize = 1;
    const WITHDRAWN: usize = 2;
    const REPLAY: usize = 4;
    const REENTERED: usize = 8;
    const CALLBACK: usize = 16;

    pub fn revoke(&self) {
        self.0.fetch_or(Self::REVOKED, Ordering::AcqRel);
    }

    /// Stop sends and record the cause at the same admission boundary.
    pub fn permissions_changed(&self) {
        self.0.fetch_or(Self::WITHDRAWN, Ordering::AcqRel);
    }

    /// Only closure without permission changes or pending observations can pass.
    pub fn revoked_and_idle(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::REVOKED
    }

    /// One update blocks both speech and reentry. A callback after
    /// admission still invalidates the run, without initiating a retry.
    pub fn report_replay(&self) {
        self.0.fetch_or(Self::REPLAY, Ordering::AcqRel);
    }

    pub fn replayed(&self) -> bool {
        self.0.load(Ordering::Acquire) & Self::REPLAY != 0
    }

    pub fn quiet(&self) -> bool {
        self.0.load(Ordering::Acquire) & !(Self::REVOKED | Self::WITHDRAWN | Self::REENTERED) == 0
    }

    // Enter before checking the sealed inbox. If it is closed, publish the
    // replay before releasing this reservation against speech and reentry.
    #[cfg(any(windows, test))]
    pub(crate) fn check_text<T>(&self, enter: impl FnOnce() -> Option<T>) -> Option<T> {
        let mut active = None;
        self.record(|| {
            active = enter();
            if active.is_none() {
                self.report_replay();
            }
            true
        });
        active
    }

    /// The first session must already be closed with departure confirmed.
    /// The SDK can clear its old permissions on disconnect. Reentry has no
    /// send rights and cannot reuse that session's grant.
    pub fn begin_reentry(&self) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & !(Self::REVOKED | Self::WITHDRAWN) == 0).then_some(state | Self::REENTERED)
            })
            .is_ok()
    }

    /// A successful comparison orders this handoff before later callbacks.
    /// The SDK cannot recall a frame once admitted.
    pub fn admit(&self) -> bool {
        self.admission_failure().is_none()
    }

    fn admission_failure(&self) -> Option<usize> {
        self.0
            .compare_exchange(0, 0, Ordering::AcqRel, Ordering::Acquire)
            .err()
    }

    // A poll or callback already holds a reservation. Check only sticky flags.
    fn is_closed(&self) -> bool {
        Self::snapshot_is_closed(self.0.load(Ordering::Acquire))
    }

    fn snapshot_is_closed(state: usize) -> bool {
        state & (Self::REVOKED | Self::WITHDRAWN | Self::REPLAY | Self::REENTERED) != 0
    }

    fn record(&self, observe: impl FnOnce() -> bool) {
        if self
            .0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(Self::CALLBACK)
            })
            .is_err()
        {
            self.revoke();
            return;
        }
        if !observe() {
            self.revoke();
        }
        self.0.fetch_sub(Self::CALLBACK, Ordering::Release);
    }
}

/// Register once per SDK client. Revoke explicitly on withdrawal or scope loss.
/// The retained SDK callback holds only a weak reference to this grant.
pub struct VoiceBridge<'client> {
    client: &'client Client,
    state: Arc<Observation<Active>>,
    watch_gate: bool,
    _expiry: Expiry,
}

impl<'client> VoiceBridge<'client> {
    /// Register the callback after validating explicit consent against a live view.
    #[cfg(windows)]
    pub fn start(
        client: &'client Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        grant: &SpeakerConsent<'_>,
    ) -> Option<Self> {
        Self::start_paired(client, control, roster, grant, Arc::default())
    }

    /// Share the same gate between both peers and their permission callbacks.
    #[cfg(windows)]
    pub fn start_paired(
        client: &'client Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        grant: &SpeakerConsent<'_>,
        gate: Arc<PairGate>,
    ) -> Option<Self> {
        Self::start_for_route(client, control, roster, grant, gate, Route::Channel)
    }

    /// Observe only SDK-marked whispers from the consented peer in the two-client room.
    /// Use `try_recv_checked` to revalidate the project roster and deafen state on delivery.
    #[cfg(windows)]
    pub fn start_whisper_paired(
        client: &'client Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        grant: &SpeakerConsent<'_>,
        gate: Arc<PairGate>,
    ) -> Option<Self> {
        if gate.is_closed() {
            return None;
        }
        let bridge =
            Self::start_for_route(client, control, roster, grant, gate.clone(), Route::Whisper);
        if bridge.is_none() {
            gate.revoke();
        }
        let bridge = bridge?;
        bridge.check_observation().ok()?;
        Some(bridge)
    }

    #[cfg(windows)]
    fn start_for_route(
        client: &'client Client,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
        grant: &SpeakerConsent<'_>,
        gate: Arc<PairGate>,
        route: Route,
    ) -> Option<Self> {
        let active = Active::new(client, grant, route, |peer| {
            let view = roster.snapshot(control).ok()?;
            let members = view.membership?;
            if view.channel != grant.room
                || members.local != grant.local.member
                || !project_members(
                    members.members.values(),
                    grant.room,
                    grant.local.member,
                    peer,
                    route == Route::Whisper,
                )
            {
                return None;
            }
            Some(Room::current(control, roster, grant.local).ok()?.scope())
        })?;
        Self::register(client, active, gate, route == Route::Whisper)
    }

    fn register(
        client: &'client Client,
        active: Active,
        gate: Arc<PairGate>,
        watch_gate: bool,
    ) -> Option<Self> {
        let route = active.route;
        let deadline = active.scope.deadline;
        let state = Arc::new(Observation::new(active, gate));
        let expiry = Expiry::start(&state, deadline)?;
        let weak_state = Arc::downgrade(&state);
        client.on_voice_data(Arc::new(move |event| {
            let Event::VoiceData(voice) = event else {
                return;
            };
            if route == Route::Channel && voice.whisper {
                return;
            }
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            state.gate.record(|| {
                let Some(mut guard) = state.try_observe() else {
                    return false;
                };
                let Some(active) = guard.as_mut() else {
                    return false;
                };
                if Instant::now() >= active.scope.deadline
                    || (watch_gate && state.gate.is_closed())
                    || active.enqueue(voice).is_err()
                {
                    state.dropped.store(true, Ordering::Release);
                    *guard = None;
                    return false;
                }
                true
            });
        }));
        Some(Self {
            client,
            state,
            watch_gate,
            _expiry: expiry,
        })
    }

    /// Synchronously clear consent and buffered audio. Call before moving rooms,
    /// closing the connection or processing a withdrawal.
    pub fn revoke(&self) {
        self.state.invalidate();
    }

    /// Non-consuming observation check for the paired sender. Keep both
    /// callbacks live and reject any intervening loss at SDK handoff.
    #[cfg(windows)]
    pub fn check_observation(&self) -> Result<(), ObservationError> {
        self.state.poll(|active| {
            if Instant::now() >= active.scope.deadline
                || (active.route == Route::Whisper
                    && (!active.scope.is_current(self.client)
                        || !active.sdk_members_match(self.client)
                        || !active.scope.is_current(self.client)
                        || self.state.gate.is_closed()))
            {
                return Err(ObservationError::Invalidated);
            }
            Ok(())
        })
    }

    /// Compatibility poll. Use `try_recv_checked` to distinguish errors from no packet.
    #[cfg(windows)]
    pub fn try_recv(
        &self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
    ) -> Option<OpusPacket> {
        self.try_recv_checked(control, roster).ok().flatten()
    }

    /// Poll one SDK observation. `Ok(None)` means the checked queue was empty.
    /// The poll cannot establish silence, network packet loss, or packet provenance.
    /// An observed scope change or local drop ends the grant.
    #[cfg(windows)]
    pub fn try_recv_checked(
        &self,
        control: &Control<impl Transport, impl AudioSource, impl Clock>,
        roster: &mut Roster,
    ) -> Result<Option<OpusPacket>, ObservationError> {
        self.poll_checked(|active| {
            Room::current(control, roster, active.local)
                .map(|r| r.scope())
                .ok()
                == Some(active.project)
                && (active.route == Route::Channel
                    || roster
                        .snapshot(control)
                        .ok()
                        .and_then(|view| view.membership)
                        .is_some_and(|members| {
                            members.local == active.local.member
                                && project_members(
                                    members.members.values(),
                                    active.scope.room,
                                    active.local.member,
                                    active.speaker.member,
                                    true,
                                )
                        }))
                && active.sdk_members_match(self.client)
        })
    }

    fn poll_checked(
        &self,
        current: impl FnOnce(&Active) -> bool,
    ) -> Result<Option<OpusPacket>, ObservationError> {
        self.state.poll(|active| {
            if (self.watch_gate && self.state.gate.is_closed())
                || !active.scope.is_current(self.client)
                || !current(active)
                || !active.scope.is_current(self.client)
                || (self.watch_gate && self.state.gate.is_closed())
            {
                return Err(ObservationError::Invalidated);
            }
            let packet = active.pending.pop_front();
            if packet.as_ref().is_some_and(|p| !is_recent(p.received_at)) {
                return Err(ObservationError::Dropped);
            }
            Ok(packet)
        })
    }
}

impl Drop for VoiceBridge<'_> {
    fn drop(&mut self) {
        self.revoke();
    }
}

/// Receive-only SDK observation registered against a native Rust session.
pub struct NativeVoiceBridge<'client>(VoiceBridge<'client>);

impl<'client> NativeVoiceBridge<'client> {
    /// Register once with explicit consent and confirmed Session membership.
    /// Revoke the bridge or close its gate on withdrawal.
    pub fn start(
        client: &'client Client,
        session: &Session<impl Transport, crate::projection::CaptureOff, impl Clock>,
        grant: &SpeakerConsent<'_>,
        route: Route,
        gate: Arc<PairGate>,
    ) -> Option<Self> {
        Self::register_scoped(client, session, grant, route, gate)
    }

    fn register_scoped(
        client: &'client Client,
        session: &Session<impl Transport, impl AudioSource, impl Clock>,
        grant: &SpeakerConsent<'_>,
        route: Route,
        gate: Arc<PairGate>,
    ) -> Option<Self> {
        if gate.is_closed() {
            return None;
        }
        let bridge = Active::new(client, grant, route, |peer| {
            if grant.local.context.epoch.get() != grant.session {
                return None;
            }
            session_room_scope(
                session,
                grant.local,
                grant.room,
                peer,
                route == Route::Whisper,
            )
        })
        .filter(|active| active.sdk_listener_matches(client) && active.scope.is_current(client))
        .and_then(|mut active| {
            active.native_sequence = Some(NativeSequence::default());
            VoiceBridge::register(client, active, gate.clone(), true)
        });
        if bridge.is_none() && route == Route::Whisper {
            gate.revoke();
        }
        let bridge = bridge?;
        (!gate.is_closed()).then_some(Self(bridge))
    }

    /// Poll against the original Session scope, SDK view and consent.
    /// A returned packet is an SDK observation only.
    pub fn try_recv_checked(
        &self,
        session: &Session<impl Transport, impl AudioSource, impl Clock>,
    ) -> Result<Option<OpusPacket>, ObservationError> {
        let bridge = &self.0;
        let packet = bridge.poll_checked(|active| {
            // Room::current checks the private Control instance in active.local,
            // even if a different session repeats every public counter.
            active.sdk_listener_matches(bridge.client)
                && active.sdk_members_match(bridge.client)
                && session.room_scope(active.local).ok() == Some(active.project)
        })?;
        if bridge.state.gate.is_closed() {
            self.revoke();
            return Err(ObservationError::Invalidated);
        }
        Ok(packet)
    }

    /// Withdraw consent and synchronously clear buffered observations.
    pub fn revoke(&self) {
        self.0.revoke();
    }
}

fn session_room_scope(
    session: &Session<impl Transport, impl AudioSource, impl Clock>,
    local: LocalSlot,
    room: ChannelId,
    peer: MemberId,
    exact_pair: bool,
) -> Option<wire::Scope> {
    let cursor = session.snapshot().cursor();
    let original = session.room_scope(local).ok()?;
    let view = session.roster_snapshot(cursor).ok()?;
    let members = view.membership?;
    // The roster and scope reads use separate locks. Match the scope again
    // to catch changes to either the control cursor or the roster sequence.
    (view.channel == room
        && members.local == local.member
        && project_members(members.members.iter(), room, local.member, peer, exact_pair)
        && session.room_scope(local).ok()? == original)
        .then_some(original)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_sequence_rejects_duplicates_and_old_frames_across_wrap() {
        let mut seen = NativeSequence::default();
        for next in [65534, 65535, 0, 2] {
            assert_eq!(seen.observe(next), Ok(()));
        }
        for stale in [2, 1, 0, 65535, 0x8002] {
            assert_eq!(seen.observe(stale), Err(ObservationError::Dropped));
        }
        assert_eq!(seen.observe(3), Ok(()));
    }

    #[test]
    fn only_the_expected_route_and_speaker_can_queue_voice() {
        let peer = NonZeroU16::new(9).unwrap();
        assert_eq!(Route::Channel.accepts(false, 9, peer), Ok(true));
        assert_eq!(Route::Channel.accepts(false, 7, peer), Ok(false));
        assert_eq!(Route::Channel.accepts(true, 9, peer), Ok(false));
        assert_eq!(Route::Whisper.accepts(true, 9, peer), Ok(true));

        let rejected = Err(ObservationError::Dropped);
        assert_eq!(Route::Whisper.accepts(false, 9, peer), rejected);
        for slot in [0, 7, 11] {
            assert_eq!(Route::Whisper.accepts(true, slot, peer), rejected);
            assert_eq!(Route::Whisper.accepts(false, slot, peer), rejected);
        }
    }

    #[test]
    fn whisper_room_requires_exactly_the_two_expected_regular_clients() {
        let room = ChannelId::MIN;
        let local = NonZeroU16::new(7).unwrap();
        let peer = NonZeroU16::new(9).unwrap();
        let row = |slot: NonZeroU16, uid: &str| ClientInfo {
            id: i32::from(slot.get()),
            r#type: ClientType::Voice as i32,
            channel_id: room.get(),
            uid: Some(uid.into()),
            input_muted: Some(false),
            output_muted: Some(false),
            ..Default::default()
        };
        let me = row(local, "listener");
        let speaker = row(peer, "speaker");
        let accepts = |rows: &[ClientInfo]| {
            matches_pair(rows, room, [(local, "listener"), (peer, "speaker")])
        };
        assert!(accepts(&[me.clone(), speaker.clone()]));
        assert!(accepts(&[speaker.clone(), me.clone()]));
        for muted in [None, Some(true)] {
            let mut listener = me.clone();
            listener.output_muted = muted;
            assert!(!accepts(&[listener, speaker.clone()]));
            let mut source = speaker.clone();
            source.input_muted = muted;
            assert!(!accepts(&[me.clone(), source]));
        }
        assert!(!accepts(std::slice::from_ref(&speaker)));
        assert!(!accepts(&[me.clone(), me.clone()]));
        assert!(!accepts(&[
            me.clone(),
            speaker.clone(),
            row(NonZeroU16::new(11).unwrap(), "extra"),
        ]));

        for wrong in [
            ClientInfo {
                uid: None,
                ..me.clone()
            },
            row(local, "other"),
            ClientInfo {
                channel_id: 2,
                ..me.clone()
            },
        ] {
            assert!(!accepts(&[wrong, speaker.clone()]));
        }
        for wrong in [
            row(peer, "other"),
            row(NonZeroU16::new(11).unwrap(), "speaker"),
            ClientInfo {
                r#type: 1,
                ..speaker.clone()
            },
        ] {
            assert!(!accepts(&[me.clone(), wrong]));
        }
    }

    #[test]
    fn native_scope_pins_confirmed_membership() {
        use ts6_bindings::{Command, Context, Room, SCHEMA, roster::Stamp};
        use ts6_session::{
            control::{Control, Intent},
            ports::mock::{FakeClock, MockKey, MockTransport},
            roster::{DisplayName, TalkPower},
        };
        let [local, speaker, stranger] = [1, 2, 3].map(|n| MemberId(ChannelId::new(n).unwrap()));
        let room = ChannelId::MIN;
        let control = Control::ready(
            Context::new(room, room, room),
            room,
            &MockKey {
                server: room,
                identity: room,
                locked: false,
            },
            MockTransport::default(),
            crate::projection::CaptureOff,
            FakeClock::default(),
        )
        .unwrap();
        let session = Session::open(control);
        let local = LocalSlot {
            context: session.snapshot().context,
            slot: NonZeroU16::MIN,
            member: local,
        };
        let rooms = [Room {
            id: room,
            parent: None,
            locked: false,
            visible: None,
        }];
        session.replace_tree(local.context, 1, &rooms).unwrap();
        let install = |sequence, ids: &[MemberId]| {
            let members: Vec<_> = ids
                .iter()
                .map(|&id| Member {
                    id,
                    channel: room,
                    name: DisplayName::new("member").unwrap(),
                    talk_power: TalkPower::Unknown,
                })
                .collect();
            let stamp = Stamp {
                cursor: session.snapshot().cursor(),
                sequence: ChannelId::new(sequence).unwrap(),
            };
            session.replace_roster(stamp, local.member, &members)
        };
        let scope =
            |route| session_room_scope(&session, local, room, speaker, route == Route::Whisper);
        assert_eq!(scope(Route::Whisper), None);

        install(1, &[local.member, speaker]).unwrap();
        let original = scope(Route::Whisper).unwrap();
        assert_eq!(
            install(1, &[local.member, stranger]),
            Err(ts6_bindings::roster::Error::Duplicate)
        );
        assert_eq!(scope(Route::Whisper), Some(original));
        install(2, &[local.member, speaker, stranger]).unwrap();
        assert_eq!(scope(Route::Whisper), None);
        assert_ne!(scope(Route::Channel).unwrap(), original);

        install(3, &[local.member, stranger]).unwrap();
        assert_eq!(scope(Route::Channel), None);
        install(4, &[local.member, speaker]).unwrap();
        session
            .submit(Command {
                schema: SCHEMA,
                context: local.context,
                id: ChannelId::MIN,
                intent: Intent::Deafen(true),
            })
            .unwrap();
        assert_eq!(scope(Route::Channel), None);
    }

    #[test]
    fn idle_deadline_drops_queue_without_polling_or_another_callback() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let state = Arc::new(Observation::new(tx, Arc::default()));
        let expiry = Expiry::start(&state, Instant::now() + Duration::from_millis(10)).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        // The sender drops while invalidate still holds the queue lock. Join
        // only after proving the idle deadline itself disconnected the receiver.
        drop(expiry);
        assert_eq!(state.poll(|_| Ok(())), Err(ObservationError::Invalidated));
    }

    #[test]
    fn callback_contention_during_poll_invalidates_observation() {
        let state = Observation::new((), Arc::default());
        assert_eq!(state.poll(|_| Ok(None::<()>)), Ok(None));
        assert_eq!(
            state.poll(|_| {
                assert_eq!(state.poll(|_| Ok(())), Err(ObservationError::Contended));
                assert!(state.try_observe().is_none());
                Ok(None::<()>)
            }),
            Err(ObservationError::Dropped)
        );
        assert_eq!(state.poll(|_| Ok(())), Err(ObservationError::Dropped));
        assert!(state.active.lock().unwrap().is_none());
    }

    #[test]
    fn pending_callback_loss_cannot_pass_as_empty() {
        let state = Observation::new((), Arc::default());
        let result = state.poll(|_| {
            // Pause a callback at the gap between lock failure and its store.
            state.committing.fetch_add(1, Ordering::AcqRel);
            assert!(state.active.try_lock().is_err());
            Ok(None::<()>)
        });
        assert_eq!(result, Err(ObservationError::Dropped));
        state.committing.fetch_sub(1, Ordering::AcqRel);
        assert_eq!(state.poll(|_| Ok(())), Err(ObservationError::Dropped));
        assert!(state.active.lock().unwrap().is_none());
    }

    #[test]
    fn late_text_blocks_handoff_before_the_replay_bit_is_set() {
        let gate = PairGate::default();
        assert_eq!(gate.check_text(|| Some(1)), Some(1));
        assert!(gate.admit());
        assert_eq!(
            gate.check_text(|| {
                assert!(!gate.quiet());
                assert!(!gate.admit());
                assert!(!gate.begin_reentry());
                None::<()>
            }),
            None
        );
        assert!(gate.replayed());
        assert!(!gate.quiet());
        assert!(!gate.admit());
        assert!(!gate.begin_reentry());
    }

    #[test]
    fn late_traffic_and_one_reentry_share_the_admission_point() {
        for (closed, reset) in [(false, false), (true, false), (false, true), (true, true)] {
            let gate = PairGate::default();
            if closed {
                gate.revoke();
            }
            if reset {
                gate.permissions_changed();
            }
            gate.report_replay();
            assert!(!gate.admit());
            assert!(!gate.begin_reentry());
            assert!(gate.replayed());

            let gate = PairGate::default();
            if closed {
                gate.revoke();
            }
            if reset {
                gate.permissions_changed();
            }
            gate.record(|| {
                assert!(!gate.begin_reentry());
                true
            });
            assert!(gate.begin_reentry());
            assert!(!gate.begin_reentry());
            assert!(!gate.admit());
            assert!(!gate.replayed());
            gate.report_replay();
            assert!(gate.replayed());
        }
    }

    #[test]
    fn first_observer_loss_during_second_check_blocks_the_pair() {
        let gate = Arc::new(PairGate::default());
        let first = Observation::new((), gate.clone());
        let second = Observation::new((), gate.clone());
        first.poll(|_| Ok(())).unwrap();
        second
            .poll(|_| {
                let busy = first.try_observe().unwrap();
                gate.record(|| {
                    assert!(!gate.admit());
                    first.try_observe().is_some()
                });
                drop(busy);
                Ok(())
            })
            .unwrap();
        assert!(!gate.admit());
        gate.record(|| true);
        assert!(!gate.admit());
    }

    #[test]
    fn checked_poll_loss_blocks_both_observers_before_handoff() {
        let gate = Arc::new(PairGate::default());
        let first = Observation::new((), gate.clone());
        let second = Observation::new((), gate.clone());
        first.poll(|_| Ok(())).unwrap();
        assert!(gate.admit());
        let loss = second.poll::<()>(|_| {
            assert!(!gate.admit());
            Err(ObservationError::Dropped)
        });
        assert_eq!(loss, Err(ObservationError::Dropped));
        assert!(!gate.admit());
        first.poll(|_| Ok(())).unwrap();
        assert!(!gate.admit());
    }

    #[test]
    fn withdrawal_blocks_admission_and_survives_normal_teardown() {
        let before = PairGate::default();
        assert!(before.admit());
        before.permissions_changed();
        assert!(before.is_closed());
        assert!(!before.admit());
        before.revoke();
        assert!(!before.revoked_and_idle());

        let during = PairGate::default();
        during.record(|| {
            assert!(!during.is_closed());
            during.revoke();
            assert!(during.is_closed());
            assert!(!during.revoked_and_idle());
            true
        });
        assert!(during.revoked_and_idle());
        assert!(!during.admit());
        during.permissions_changed();
        assert!(!during.revoked_and_idle());
        assert!(!during.admit());
    }

    #[test]
    fn loss_between_receive_and_handoff_is_terminal() {
        let state = Observation::new((), Arc::default());
        assert_eq!(state.poll(|_| Ok(None::<()>)), Ok(None));
        let callback = state.try_observe().unwrap();
        assert!(state.try_observe().is_none());
        drop(callback);
        assert_eq!(state.poll(|_| Ok(())), Err(ObservationError::Dropped));
        assert!(state.active.lock().unwrap().is_none());
    }

    #[test]
    fn revoked_observation_cannot_poll_as_empty() {
        let state = Observation::new((), Arc::default());
        state.invalidate();
        assert_eq!(state.poll(|_| Ok(())), Err(ObservationError::Invalidated));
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
