use super::{AudioSource, Clock, Cursor, Error, Owner, Session, State, Transport};
use std::num::{NonZeroU16, NonZeroU64};
use ts6_audio::wire::{
    self,
    playout::{self, Burst, Decoder, Playout},
    IncomingPacket, LocalSlot, MappedSpeaker, PacketKind, PacketOrigin, Room, Scope,
};
use ts6_audio::{
    CaptureCallback, CaptureRegistrations, CaptureSender, CaptureSource, PacketAdmission, PcmFrame,
    PlaybackCallback, PlaybackWriter,
};
use ts6_session::{
    control::Control,
    roster::{Roster, Stamp},
};

/// Worker-owned decoder, reorder window and the writer for its current route.
/// Keep this worker across route replacements to retain playout replay floors.
pub struct RoomPlayback<D: Decoder> {
    playout: Playout<D>,
    active: Option<PlaybackRoute>,
}

struct PlaybackRoute {
    local: LocalSlot,
    stamp: Stamp,
    scope: Scope,
    id: NonZeroU64,
    writer: PlaybackWriter,
}

impl<D: Decoder> RoomPlayback<D> {
    /// Cancel the route, discarding queued and partially rendered device PCM.
    /// Use the playout clock and quiesce the retired native callback separately.
    pub fn stop(&mut self, now_ms: u64) {
        if let Some(route) = self.active.take() {
            let id = route.id;
            drop(route);
            self.playout
                .sync(None, id, now_ms)
                .expect("clearing cannot admit a route");
        }
    }
}

impl<T: Transport, A: AudioSource, C: Clock> Session<T, A, C> {
    /// Read the current room scope even when the owner has capture disabled.
    /// Each incoming packet still needs separate authenticated evidence.
    pub fn room_scope(&self, local: LocalSlot) -> Result<Scope, wire::Error> {
        let mut state = self.lock();
        let State { owner, roster, .. } = &mut *state;
        let Owner::Open(control) = owner else {
            return Err(wire::Error::Roster(super::roster::Error::Closed));
        };
        Ok(current_room(control, roster.as_mut(), local, None)?.scope())
    }
}

impl<T: Transport, C: Clock> Session<T, CaptureSource, C> {
    /// Claim this session's current PTT endpoints once. Returns `None` without
    /// consuming the handoff if the session is closed or capture is ineligible.
    pub fn take_capture(
        &self,
        registrations: &mut CaptureRegistrations,
    ) -> Option<(CaptureCallback, CaptureSender)> {
        let state = self.lock();
        let Owner::Open(control) = &state.owner else {
            return None;
        };
        registrations.take_for(control)
    }

    /// Encode and synchronously send at most one frame from the original capture
    /// registration. Use its monotonic clock and the reserved parent packet ID.
    /// Encoder and send run under the session lock and must neither block nor
    /// reenter the session. The transport must send within the closure.
    pub fn transmit_room_next<R>(
        &self,
        original: (LocalSlot, Scope),
        sender: &mut CaptureSender,
        capture_clock: &impl Clock,
        parent_packet_id: u16,
        encode: impl FnOnce(&PcmFrame, &mut [u8]) -> Option<usize>,
        send: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, wire::Error> {
        self.with_room_transmit(original, |control, room| {
            room.transmit_next(
                control,
                sender,
                capture_clock,
                parent_packet_id,
                encode,
                send,
            )
        })
    }

    /// Synchronously send an end marker for the original room and capture
    /// registration while capture is still authorized and its ring is open.
    /// Use the reserved parent packet ID. Send runs under the session lock
    /// and must neither block nor reenter the session.
    pub fn transmit_room_end<R>(
        &self,
        original: (LocalSlot, Scope),
        sender: &CaptureSender,
        parent_packet_id: u16,
        send: impl FnOnce(&[u8]) -> R,
    ) -> Result<Option<R>, wire::Error> {
        self.with_room_transmit(original, |control, room| {
            room.transmit_capture_end(control, sender, parent_packet_id, send)
        })
    }

    fn with_room_transmit<R>(
        &self,
        (local, scope): (LocalSlot, Scope),
        transmit: impl FnOnce(&Control<T, CaptureSource, C>, Room<'_>) -> Result<Option<R>, wire::Error>,
    ) -> Result<Option<R>, wire::Error> {
        let mut state = self.lock();
        let State { owner, roster, .. } = &mut *state;
        let Owner::Open(control) = owner else {
            return Err(wire::Error::Roster(super::roster::Error::Closed));
        };
        let room = current_room(control, roster.as_mut(), local, None)?;
        if room.scope() != scope {
            return Err(wire::Error::StaleScope);
        }
        transmit(control, room)
    }

    /// Create a worker for this session's room playout. Device callbacks use
    /// only the endpoint returned by [Self::start_room_playback].
    pub fn room_playout<D: Decoder>(&self, decoder: D) -> RoomPlayback<D> {
        RoomPlayback {
            playout: Playout::new(decoder),
            active: None,
        }
    }

    /// Bind a fresh route to a current room and completed enter view. Use
    /// increasing route IDs and one monotonic millisecond clock for playout.
    pub fn start_room_playback(
        &self,
        worker: &mut RoomPlayback<impl Decoder>,
        local: LocalSlot,
        stamp: Stamp,
        route: NonZeroU64,
        now_ms: u64,
    ) -> Result<PlaybackCallback, Error> {
        let (cursor, scope) = {
            let mut state = self.lock();
            // A delayed request cannot revoke a different, current route.
            // Retire only an invalid incumbent before validating the proposal.
            if let Some(active) = worker.active.as_ref() {
                if active_room(&mut state, active, None).is_err() {
                    worker.stop(now_ms);
                } else if route <= active.id {
                    return Err(Error::Stale);
                }
            }
            let State { owner, roster, .. } = &mut *state;
            let Owner::Open(control) = owner else {
                worker.stop(now_ms);
                return Err(Error::Closed);
            };
            let room = current_room(control, roster.as_mut(), local, Some(stamp))
                .map_err(playback_start_error)?;
            worker.stop(now_ms);
            worker
                .playout
                .sync(Some(&room), route, now_ms)
                .map_err(|_| Error::Stale)?;
            (control.snapshot().cursor(), room.scope())
        };

        // Use normal playback admission so Control's timeout handling,
        // publication and device revocation still apply.
        let result = self.start_playback(cursor).and_then(|(writer, callback)| {
            worker.active = Some(PlaybackRoute {
                local,
                stamp,
                scope,
                id: route,
                writer,
            });
            self.sync_room_playback(worker, now_ms)?;
            Ok(callback)
        });
        if result.is_err() {
            worker
                .playout
                .sync(None, route, now_ms)
                .expect("clearing cannot admit a route");
        }
        result
    }

    /// Observe authority changes before continuing playback. Call immediately
    /// after Control or roster observations. Loss of authority retires the
    /// worker's route and silences its device callback.
    pub fn sync_room_playback(
        &self,
        worker: &mut RoomPlayback<impl Decoder>,
        now_ms: u64,
    ) -> Result<(), Error> {
        self.with_room_playback(worker, None, now_ms, |_, _, _, _| Ok(()))
            .map_err(|error| match error {
                playout::Error::Wire(error) => playback_start_error(error),
                _ => Error::Stale,
            })
    }

    /// Admit one deframed packet with its original stamp, packet origin, route
    /// and burst evidence. Missing provenance never falls back to a slot lookup.
    pub fn receive_room_packet(
        &self,
        worker: &mut RoomPlayback<impl Decoder>,
        stamp: Stamp,
        (kind, bytes, origin): (PacketKind, &[u8], Option<PacketOrigin>),
        (route, burst): (NonZeroU64, Burst),
        now_ms: u64,
    ) -> Result<PacketAdmission, playout::Error> {
        self.with_room_playback(
            worker,
            origin.map(|origin| (stamp, origin.slot)),
            now_ms,
            |room, playout, _, mapped| {
                let voice = IncomingPacket::from_authenticated_parent(kind, bytes, origin)
                    .map_err(playout::Error::Wire)?;
                playout.receive(
                    room,
                    playout::Packet {
                        voice,
                        route,
                        burst,
                    },
                    |_| mapped,
                    now_ms,
                )
            },
        )
    }

    /// Decode at most the latest due mix and queue it to the current route
    /// under the same lock as roster and Control mutations. Decoder calls must
    /// be bounded and must neither block nor reenter the session.
    pub fn play_room_due(
        &self,
        worker: &mut RoomPlayback<impl Decoder>,
        now_ms: u64,
    ) -> Result<bool, playout::Error> {
        self.with_room_playback(worker, None, now_ms, |room, playout, writer, _| {
            let mut pcm = [0; ts6_audio::FRAME_SAMPLES];
            Ok(playout.mix_due(room, now_ms, &mut pcm) && writer.queue(&pcm))
        })
    }

    fn with_room_playback<D: Decoder, R>(
        &self,
        worker: &mut RoomPlayback<D>,
        lookup: Option<(Stamp, NonZeroU16)>,
        now_ms: u64,
        apply: impl FnOnce(
            &Room<'_>,
            &mut Playout<D>,
            &mut PlaybackWriter,
            Option<MappedSpeaker>,
        ) -> Result<R, playout::Error>,
    ) -> Result<R, playout::Error> {
        let mut state = self.lock();
        let Some(active) = &mut worker.active else {
            return Err(playout::Error::StaleRoute);
        };
        let (room, mapped) = match active_room(&mut state, active, lookup) {
            Ok(current) => current,
            Err(error) => {
                worker.stop(now_ms);
                return Err(playout::Error::Wire(error));
            }
        };
        let result = apply(&room, &mut worker.playout, &mut active.writer, mapped);
        if matches!(result, Err(playout::Error::SlotConflict)) {
            worker.stop(now_ms);
        }
        result
    }

    /// Send at most one fresh frame at the synchronous transport boundary.
    /// Call from the Rust session worker with the capture clock. The closure
    /// runs serialized with mute and close and must neither block nor reenter
    /// this session. Never defer a send or forward PCM to managed callbacks.
    pub fn transmit_next<R>(
        &self,
        sender: &mut CaptureSender,
        now_ms: u64,
        send: impl FnOnce(&PcmFrame, u64) -> R,
    ) -> Option<R> {
        let state = self.lock();
        let Owner::Open(control) = &state.owner else {
            return None;
        };
        sender.transmit_next(control, now_ms, send)
    }

    /// Register a fresh Rust playout worker and device endpoint for this room.
    /// Bind the writer to the original receive stream. Discard the decoder,
    /// mixer and queued input when replacing it. Quiesce the old device before
    /// releasing callbacks. Already submitted hardware buffers are host-owned.
    pub fn start_playback(
        &self,
        cursor: Cursor,
    ) -> Result<(PlaybackWriter, PlaybackCallback), Error> {
        self.change(|control| control.start_playback(cursor))
    }
}

fn current_room<'a>(
    control: &'a Control<impl Transport, impl AudioSource, impl Clock>,
    roster: Option<&'a mut Roster>,
    local: LocalSlot,
    stamp: Option<Stamp>,
) -> Result<Room<'a>, wire::Error> {
    let roster = roster.ok_or(wire::Error::MembershipUnavailable)?;
    let local_slot_matches = stamp.is_none_or(|stamp| {
        roster
            .resolve_slot(control, stamp, local.slot)
            .map(|identity| identity.member.id)
            == Some(local.member)
    });
    let room = Room::current(control, roster, local)?;
    if !local_slot_matches {
        return Err(wire::Error::LocalIdentity);
    }
    Ok(room)
}

fn active_room<'a>(
    state: &'a mut State<impl Transport, CaptureSource, impl Clock>,
    active: &PlaybackRoute,
    lookup: Option<(Stamp, NonZeroU16)>,
) -> Result<(Room<'a>, Option<MappedSpeaker>), wire::Error> {
    let State { owner, roster, .. } = state;
    let Owner::Open(control) = owner else {
        return Err(wire::Error::Roster(super::roster::Error::Closed));
    };
    let mapped = lookup.and_then(|(stamp, slot)| {
        let identity = roster.as_ref()?.resolve_slot(control, stamp, slot)?;
        Some(MappedSpeaker {
            scope: active.scope,
            slot,
            member: identity.member.id,
        })
    });
    let room = current_room(control, roster.as_mut(), active.local, Some(active.stamp))?;
    if room.scope() != active.scope {
        return Err(wire::Error::StaleScope);
    }
    Ok((room, mapped))
}

fn playback_start_error(error: wire::Error) -> Error {
    match error {
        wire::Error::Roster(super::roster::Error::Closed) => Error::Closed,
        wire::Error::StaleScope | wire::Error::Roster(super::roster::Error::Stale) => Error::Stale,
        wire::Error::Deafened | wire::Error::LocalIdentity => Error::Denied,
        _ => Error::NotReady,
    }
}
