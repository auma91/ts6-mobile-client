//! Disposable, synthetic-only two-client voice. The SDK queues plaintext.
//! This path never reads a device, changes the room, or decodes callback bytes.
use super::*;
use crate::lab::{Admitted, Watch};
use std::num::NonZeroU16;
use tokio::time::{Instant as Deadline, sleep, timeout_at};
use ts6_audio::{
    CaptureSource, capture_source,
    wire::{LocalSlot, Speech},
};
use ts6_codec_probe::track::Track;
use ts6_session::control::{Capability, Evidence, Permissions, Update};
use tsclient_rs::{ClientUpdateProperties, Codec};
use windows_compat::{
    connection::describe,
    lab_policy::{self, Placement},
    voice::{PairGate, SpeakerConsent, VoiceBridge},
};

const TALK: &str = "i_client_talk_power";
type Checked<T> = Result<T, &'static str>;

struct Window<'a> {
    clients: [&'a Client; 2],
    sessions: [(u64, i32); 2],
    room: Id,
    placements: [&'a Placement<'a>; 2],
    deadline: Instant,
    cancel: Arc<PairGate>,
}

fn online(c: &Client) -> bool {
    let rows = c.clients_in(c.channel_id());
    rows.len() == 2
        && rows.iter().all(|r| {
            r.input_muted == Some(false)
                && r.output_muted == Some(false)
                && r.input_hardware == Some(true)
                && r.output_hardware == Some(true)
        })
}

fn authorize(cancel: &PairGate, deadline: Instant) -> Run {
    if Instant::now() >= deadline || !cancel.admit() {
        return Err("speech_scope");
    }
    Ok(())
}

fn after_mute(cancel: &PairGate, deadline: Instant, scope: Run) -> Run {
    if Instant::now() >= deadline || !cancel.revoked_and_idle() {
        return Err("speech_scope");
    }
    scope
}

impl Window<'_> {
    fn check(&self) -> Run {
        authorize(&self.cancel, self.deadline)?;
        self.scope()
    }

    fn scope(&self) -> Run {
        if self.clients.map(|c| (c.session(), c.client_id())) != self.sessions {
            return Err("speech_scope");
        }
        lab_policy::approve_placed(self.placements, self.room)
    }

    async fn prepare(&self) -> Checked<[u64; 2]> {
        self.check()?;
        for c in self.clients {
            // Announce the virtual source and memory sink only in this mode.
            c.update_client(&ClientUpdateProperties {
                input_muted: Some(false),
                output_muted: Some(false),
                input_hardware: Some(true),
                output_hardware: Some(true),
                ..Default::default()
            })
            .await
            .map_err(describe)?;
            self.check()?;
        }
        while !self.clients.into_iter().all(online) {
            self.check()?;
            sleep(Duration::from_millis(20)).await;
        }
        let revisions = self.clients.map(Client::view_revision);
        for c in self.clients {
            let grant = c
                .get_own_permission(TALK)
                .await
                .map_err(|_| "speech_permission")?;
            let needed = c
                .channel(self.room.get())
                .and_then(|ch| ch.needed_talk_power)
                .ok_or("speech_channel")?;
            if grant.name != TALK || grant.value < needed {
                return Err("speech_permission");
            }
        }
        self.check()?;
        if self.clients.map(Client::view_revision) != revisions {
            return Err("speech_changed");
        }
        Ok(revisions)
    }
}

struct Leg<'a> {
    app: Control<Port<'a>, CaptureSource, Elapsed>,
    clock: Elapsed,
    roster: Roster,
    capture: synthetic::Capture,
    playback: synthetic::Playback,
    receiver: VoiceBridge<'a>,
}

fn slot(client: &Client) -> Checked<NonZeroU16> {
    u16::try_from(client.client_id())
        .ok()
        .and_then(NonZeroU16::new)
        .ok_or("speech_slot")
}

impl<'a> Leg<'a> {
    fn open(
        view: &'a Projection<'a>,
        track: &Track,
        peer: &Client,
        window: &Window<'_>,
        quit: &'a Cell<bool>,
        outbox: &'a channel::Outbox,
    ) -> Checked<Self> {
        let active = &view.active;
        if view.incomplete_room || !active.current() {
            return Err("speech_identity");
        }
        let clock = Elapsed(Instant::now());
        let (source, mut registrations) = capture_source();
        let port = Port {
            active,
            bound: None,
            quit,
            outbox,
        };
        let keys = LegacyKey(active);
        let mut app = Control::ready(active.scope, active.room, &keys, port, source, clock)
            .map_err(|_| "speech_admission")?;
        let context = app.snapshot().context;
        app.replace_tree(context, 1, &view.rooms)
            .map_err(|_| "speech_tree")?;
        app.update(
            context,
            2,
            Update::Permissions(
                active.room,
                Permissions {
                    talk: Capability::Available(Evidence::ServerPermissions),
                    ..Default::default()
                },
            ),
        )
        .map_err(|_| "speech_talk")?;
        // The only producer for this registration is a fixed Track.
        app.update(context, 3, Update::MicPermission(true))
            .map_err(|_| "speech_source")?;
        let capture = synthetic::Capture::begin(
            &mut app,
            &mut registrations,
            track.active_control().ok_or("speech_source")?,
            clock.now_ms(),
        )?;
        let playback = synthetic::Playback::open(&mut app)?;
        let mut roster = Roster::new(&app);
        let stamp = Stamp {
            cursor: app.snapshot().cursor(),
            sequence: Id::MIN,
        };
        roster
            .replace(&app, stamp, view.local, &view.members)
            .map_err(|_| "speech_roster")?;
        let uid = Zeroizing::new(peer.uid());
        let consent = SpeakerConsent {
            slot: slot(peer)?,
            uid: &uid,
            session: active.scope.epoch.get(),
            revision: active.revision,
            room: active.room,
            local: LocalSlot {
                context,
                slot: slot(active.client)?,
                member: view.local,
            },
            identities: &view.uids,
            deadline: window.deadline,
        };
        let receiver = VoiceBridge::start_paired(
            active.client,
            &app,
            &mut roster,
            &consent,
            window.cancel.clone(),
        )
        .ok_or("speech_receiver")?;
        Ok(Self {
            app,
            clock,
            roster,
            capture,
            playback,
            receiver,
        })
    }

    fn send(
        &mut self,
        track: &mut Track,
        peer: &VoiceBridge<'_>,
        window: &Window<'_>,
        side: usize,
        check: &impl Fn() -> Run,
    ) -> Run {
        let Some(pcm) = track.next_frame().copied() else {
            return Ok(());
        };
        self.capture
            .frame(&self.app, &pcm, self.clock.now_ms(), |pcm, guard, at| {
                let bytes = track.encode(pcm, Instant::now()).ok_or("speech_encode")?;
                check()?;
                if guard.is_closed() || self.clock.now_ms().saturating_sub(at) > 20 {
                    return Err("speech_stale");
                }
                self.receiver
                    .check_observation()
                    .map_err(|_| "speech_observer")?;
                peer.check_observation().map_err(|_| "speech_observer")?;
                // No more view reads, codec work or awaits before SDK enqueue.
                authorize(&window.cancel, window.deadline)?;
                window.clients[side]
                    .send_voice(bytes, Codec::OpusVoice as i32)
                    .map_err(describe)
            })
    }

    fn receive(&mut self, other: &mut Track) -> Run {
        while let Some(packet) = self
            .receiver
            .try_recv_checked(&self.app, &mut self.roster)
            .map_err(|_| "speech_observer")?
        {
            let Speech::Audio(audio) = packet.speech().map_err(|_| "speech_frame")? else {
                return Err("speech_end");
            };
            let decoded = other
                .observe(audio.as_bytes(), packet.sequence, packet.received_at)
                .ok_or("speech_match")?;
            self.playback.render(&decoded)?;
        }
        Ok(())
    }

    fn mute(&mut self) -> Run {
        self.receiver.revoke();
        self.capture.mute(&mut self.app, self.clock.now_ms())?;
        self.playback.deafen_and_close(&mut self.app)
    }
}

async fn pump(window: &Window<'_>, handles: [Id; 2], mut tracks: [Track; 2]) -> Run {
    let revisions = window.prepare().await?;
    let [a, b] = window.clients;
    let views = [project(a, handles[0])?, project(b, handles[1])?];
    let check = || {
        window.check()?;
        if !window.clients.into_iter().all(online)
            || window.clients.map(Client::view_revision) != revisions
            || views.iter().any(|v| !v.active.current())
        {
            return Err("speech_changed");
        }
        Ok(())
    };
    check()?;
    let quit = [Cell::new(false), Cell::new(false)];
    let outbox = [channel::Outbox::default(), channel::Outbox::default()];
    let mut legs = [
        Leg::open(&views[0], &tracks[0], b, window, &quit[0], &outbox[0])?,
        Leg::open(&views[1], &tracks[1], a, window, &quit[1], &outbox[1])?,
    ];
    let tick = Duration::from_millis(20);
    let mut next = Instant::now();
    let mut drain = None;
    loop {
        check()?;
        for i in 0..2 {
            legs[i].receive(&mut tracks[1 - i])?;
        }
        if let Some(until) = drain {
            if Instant::now() >= until {
                break;
            }
        } else {
            let [left, right] = &mut legs;
            left.send(&mut tracks[0], &right.receiver, window, 0, &check)?;
            right.send(&mut tracks[1], &left.receiver, window, 1, &check)?;
            if tracks.iter().all(|t| t.next_frame().is_none()) {
                drain = Some(Instant::now() + Duration::from_millis(270));
            }
        }
        // Do not catch up by queuing a burst after a slow tick.
        next = (next + tick).max(Instant::now() + Duration::from_millis(15));
        tokio::time::sleep_until(next.into()).await;
    }
    check()?;
    // Start observing before either project capture closes. Do not leave
    // a blind interval between the drain, mute, and SDK updates.
    for c in window.clients {
        let flag = window.cancel.clone();
        c.on_voice_data(Arc::new(move |_| flag.report_replay()));
    }
    for leg in &mut legs {
        leg.mute()?;
    }
    if !quit.iter().all(Cell::get) {
        return Err("speech_close");
    }
    for (index, track) in tracks.into_iter().enumerate() {
        let report = track.finish().ok_or("speech_incomplete")?;
        println!(
            "synthetic_direction={index} sent={} matched={} max_delay_ms={}",
            report.sent,
            report.matched,
            report.max_delay.as_millis()
        );
    }
    Ok(())
}

pub(crate) async fn run(
    sides: [&Admitted<'_>; 2],
    room: Id,
    deadline: Deadline,
    tracks: Option<[Track; 2]>,
    watch: &Watch,
) -> Run {
    let tracks = tracks.ok_or("speech_source")?;
    let placements = sides.map(|s| &s.placement);
    let clients = placements.map(Placement::client);
    let window = Window {
        clients,
        room,
        placements,
        deadline: deadline.into_std(),
        sessions: clients.map(|c| (c.session(), c.client_id())),
        cancel: watch.gate.clone(),
    };
    let result = timeout_at(deadline, pump(&window, sides.map(|s| s.handle), tracks))
        .await
        .unwrap_or(Err("speech_deadline"));
    // The project controls have closed, including on cancellation. Restore both
    // SDK mutes even on partial preparation, then use the common disconnect.
    let restore = |i: usize| {
        sides[i]
            .mute
            .observe(clients[i], window.sessions[i].1, room, report)
    };
    let (left, right) = timeout(Duration::from_secs(4), async {
        tokio::join!(restore(0), restore(1))
    })
    .await
    .map_err(|_| "speech_restore_timeout")?;
    left?;
    right?;
    result?;
    sleep(Duration::from_millis(350)).await;
    after_mute(&window.cancel, window.deadline, window.scope())?;
    if watch.gate.replayed()
        || clients.iter().any(|c| {
            c.clients_in(room.get())
                .iter()
                .any(|r| r.input_muted != Some(true))
        })
    {
        return Err("speech_after_mute");
    }
    println!(
        "both_project_closed=true ptt_release_checked=true active_capture_blocked=true memory_playback_checked=true deafen_checked=true both_muted=true no_voice_callbacks_after_mute_ms=350"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revoke_or_expire_between_view_read_and_handoff() {
        let cancel = Arc::new(PairGate::default());
        let until = Instant::now() + Duration::from_secs(5);
        assert!(authorize(&cancel, until).is_ok());
        assert!(authorize(&cancel, Instant::now()).is_err());
        assert!(after_mute(&cancel, until, Ok(())).is_err());
        cancel.revoke();
        assert!(after_mute(&cancel, until, Ok(())).is_ok());
        assert!(after_mute(&cancel, Instant::now(), Ok(())).is_err());
        assert!(after_mute(&cancel, until, Err("scope")).is_err());
        assert!(authorize(&cancel, until).is_err());
        cancel.permissions_changed();
        assert!(after_mute(&cancel, until, Ok(())).is_err());
    }
}
