//! Unattended channel check in an operator-confirmed restricted test room.
//! Never reached from regular login. No room moves, device I/O or retries.
use super::*;
use std::sync::atomic::AtomicBool;
use tokio::{
    sync::oneshot,
    time::{Instant as Deadline, timeout_at},
};
use windows_compat::lab_policy::Placement;
use windows_compat::lab_text::{ConfirmedAudience, Member, Pair};

pub(crate) mod native;

type Id = NonZeroU64;
type Participant = (Client, Id, Mute);

pub(crate) struct Admitted<'a> {
    pub(crate) placement: Placement<'a>,
    pub(crate) handle: Id,
    pub(crate) mute: &'a Mute,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Chat,
    Rejoin,
    #[cfg(feature = "lab-speech")]
    Speech,
    #[cfg(feature = "lab-speech")]
    Conversation,
}
impl Mode {
    pub(super) fn from_flag(flag: &std::ffi::OsStr) -> Option<Self> {
        match flag.to_str()? {
            "--sdk-lab-chat-once" => Some(Self::Chat),
            "--sdk-lab-rejoin-once" => Some(Self::Rejoin),
            #[cfg(feature = "lab-speech")]
            "--sdk-lab-voice-once" => Some(Self::Speech),
            #[cfg(feature = "lab-speech")]
            "--sdk-lab-conversation-once" => Some(Self::Conversation),
            _ => None,
        }
    }
    fn rejoin(self) -> bool {
        match self {
            Self::Rejoin => true,
            #[cfg(feature = "lab-speech")]
            Self::Conversation => true,
            _ => false,
        }
    }

    #[cfg(feature = "lab-speech")]
    fn speech(self) -> bool {
        matches!(self, Self::Speech | Self::Conversation)
    }

    fn header(self) -> &'static str {
        match self {
            Self::Chat => "restricted-lab-v1",
            Self::Rejoin => "restricted-lab-rejoin-v1",
            #[cfg(feature = "lab-speech")]
            Self::Speech => "restricted-lab-synthetic-plaintext-v1",
            #[cfg(feature = "lab-speech")]
            Self::Conversation => "restricted-lab-chat-synthetic-plaintext-rejoin-v1",
        }
    }
}

struct Request {
    destination: Destination,
    password: Zeroizing<String>,
}

struct Destination {
    server: Zeroizing<String>,
    room: Id,
    target: SocketAddr,
    profile: Profile,
}

impl Destination {
    async fn welcome<'a>(&'a self, client: &'a mut Client) -> Result<Placement<'a>, &'static str> {
        welcome(client).await?;
        match self.profile {
            Profile::LoopbackOnly => {
                Placement::loopback(client, &self.server, self.room, self.target).await
            }
            Profile::Direct => {
                let placement = Placement::direct(client, &self.server, self.room);
                placement
                    .current()
                    .then_some(placement)
                    .ok_or("lab_destination")
            }
        }
    }
}

// Private pipe only. The operator confirms access restrictions independently.
// The expected virtual server ID checks placement after the SDK handshake.
// It cannot replace a shipping pre-credential pin.
fn parse(input: impl Read, mode: Mode, profile: Profile) -> Option<Request> {
    parse_record(input, mode.header(), profile)
}

fn parse_record(input: impl Read, header: &str, profile: Profile) -> Option<Request> {
    let record = scoped_record(input, profile)?;
    let mut fields = record.strip_prefix(profile.prefix())?.splitn(4, '\n');
    if fields.next()? != header {
        return None;
    }
    let server = fields.next()?;
    if server.is_empty() || server.len() > 128 || !server.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let room = fields.next()?.parse::<Id>().ok()?;
    let (target, password) = credentials(fields.next()?, profile)?;
    Some(Request {
        destination: Destination {
            server: Zeroizing::new(server.to_owned()),
            room,
            target,
            profile,
        },
        password,
    })
}

struct Ready {
    send: oneshot::Sender<()>,
    wait: oneshot::Receiver<()>,
}
fn barrier() -> [Ready; 2] {
    let (a, rx_a) = oneshot::channel();
    let (b, rx_b) = oneshot::channel();
    [
        Ready {
            send: a,
            wait: rx_b,
        },
        Ready {
            send: b,
            wait: rx_a,
        },
    ]
}
impl Ready {
    async fn wait(self) -> Run {
        self.send.send(()).map_err(|_| "lab_peer_stopped")?;
        self.wait.await.map_err(|_| "lab_peer_stopped")
    }
}

pub(super) struct Step<'a> {
    pub(super) pair: &'a Pair<'a>,
    placements: [&'a Placement<'a>; 2],
    ready: Ready,
    body: Zeroizing<String>,
}
impl Step<'_> {
    pub(super) async fn ready(self) -> Result<Zeroizing<String>, &'static str> {
        self.ready.wait().await?;
        if !self.placements.iter().all(|proof| proof.current()) {
            return Err("lab_destination");
        }
        Ok(self.body)
    }
}

// The operator restricts access throughout the run. This additional live
// check can reject a visible bystander before another login is attempted.
fn sole_member(
    rows: &[tsclient_rs::ClientInfo],
    slot: i32,
    uid: &str,
    room: Id,
    require_mute: bool,
) -> bool {
    let [me] = rows else { return false };
    slot > 0
        && !uid.is_empty()
        && matches_occupant(me, slot, uid, room)
        && (!require_mute || me.input_muted == Some(true))
}

fn alone(placement: &Placement<'_>, room: Id, require_mute: bool) -> bool {
    let client = placement.client();
    let revision = client.view_revision();
    placement.current()
        && sole_member(
            &client.clients_in(room.get()),
            client.client_id(),
            &Zeroizing::new(client.uid()),
            room,
            require_mute,
        )
        && client.view_revision() == revision
}

async fn connect<'a>(
    side: &'a mut Participant,
    destination: &'a Destination,
    first: bool,
) -> Result<Admitted<'a>, &'static str> {
    let (client, handle, mute) = side;
    let placement = destination.welcome(client).await?;
    let client = placement.client();
    if first && !alone(&placement, destination.room, false) {
        return Err("lab_audience");
    }
    mute.observe(client, client.client_id(), destination.room)
        .await?;
    Ok(Admitted {
        placement,
        handle: *handle,
        mute,
    })
}

fn visible(client: &Client, room: Id, peer: &str) -> bool {
    let rows = client.clients_in(room.get());
    rows.len() == 2
        && rows.iter().any(|c| {
            c.id != client.client_id()
                && c.uid.as_deref() == Some(peer)
                && c.input_muted == Some(true)
        })
}

// Both connections have already been muted. Allow the two views to converge
// before pinning revision numbers. Never wait out an unexpected participant.
async fn settle(placements: [&Placement<'_>; 2], room: Id) -> Run {
    let [left, right] = placements.map(Placement::client);
    let uids = [Zeroizing::new(left.uid()), Zeroizing::new(right.uid())];
    if uids[0].is_empty() || uids[1].is_empty() || uids[0] == uids[1] {
        return Err("lab_identity");
    }
    loop {
        for placement in placements {
            let c = placement.client();
            if !placement.current()
                || !c.self_client().is_some_and(|r| r.input_muted == Some(true))
                || c.clients_in(room.get()).iter().any(|r| {
                    !uids
                        .iter()
                        .any(|uid| r.uid.as_deref() == Some(uid.as_str()))
                })
            {
                return Err("lab_audience");
            }
        }
        if visible(left, room, &uids[1]) && visible(right, room, &uids[0]) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn prepare<'l, 'r, 'd>(
    left: &'l mut Participant,
    right: &'r mut Participant,
    destination: &'d Destination,
) -> Result<(Admitted<'l>, Admitted<'r>), &'static str>
where
    'd: 'l + 'r,
{
    let left = connect(left, destination, true).await?;
    // The mute update awaited the SDK. Recheck before admitting a peer.
    if !alone(&left.placement, destination.room, true) {
        return Err("lab_audience");
    }
    let right = connect(right, destination, false).await?;
    settle([&left.placement, &right.placement], destination.room).await?;
    Ok((left, right))
}

// This latch outlives the first connection. SDK permission revocation,
// including normal permission reset on disconnect, never clears it.
#[derive(Clone, Default)]
pub(crate) struct Watch {
    pub(crate) gate: Arc<windows_compat::voice::PairGate>,
}

impl Watch {
    fn unexpected(&self) {
        self.gate.report_replay();
    }

    #[cfg(feature = "lab-speech")]
    fn before_speech(
        &self,
        original: [(u64, i32, u64); 2],
        current: [(u64, i32, u64); 2],
        deadline: Deadline,
    ) -> Run {
        self.ensure_quiet()?;
        if current != original || Deadline::now() >= deadline || !self.gate.admit() {
            return Err("lab_transition");
        }
        Ok(())
    }

    fn ensure_quiet(&self) -> Run {
        if !self.gate.quiet() {
            return Err("lab_replay");
        }
        Ok(())
    }
}

async fn exchange(sides: [&Admitted<'_>; 2], room: Id, deadline: Deadline, watch: &Watch) -> Run {
    let placements = sides.map(|side| &side.placement);
    let clients = placements.map(Placement::client);
    let ids = clients.map(|c| Zeroizing::new(c.uid()));
    let mut nonce = [0u8; 8];
    getrandom::getrandom(&mut nonce).map_err(|_| "lab_nonce")?;
    let words = ["left", "right"]
        .map(|side| Zeroizing::new(format!("TS6 lab {side} {:016x}", u64::from_be_bytes(nonce))));
    let audience = ConfirmedAudience {
        channel: room.get(),
        members: std::array::from_fn(|i| Member {
            uid: &ids[i],
            slot: clients[i].client_id(),
            session: clients[i].session(),
            revision: clients[i].view_revision(),
            synthetic_text: &words[i],
        }),
    };
    if !placements.iter().all(|proof| proof.current()) {
        return Err("lab_destination");
    }
    let pair = Pair::bind_monitored(clients, &audience, deadline.into_std(), watch.gate.clone())
        .map_err(|_| "lab_bind")?;
    let [a, b] = barrier();
    let plan = |me: usize, ready| {
        channel::Plan::paired(
            room,
            ids[1 - me].to_string(),
            words[1 - me].to_string(),
            Step {
                pair: &pair,
                placements,
                ready,
                body: words[me].clone(),
            },
        )
    };
    let clock = Elapsed(Instant::now());
    // Always drive both owners through Control::close, even on a failed leg.
    let admit = |i: usize, ready| {
        state::admit(
            clients[i],
            sides[i].handle,
            clock,
            sides[i].mute,
            deadline,
            Some(plan(i, ready)),
        )
    };
    let (one, two) = tokio::join!(admit(0, a), admit(1, b));
    one?;
    two?;
    timeout_at(deadline, pair.finish())
        .await
        .map_err(|_| "lab_deadline")?
        .map_err(|_| "lab_observation")?;
    if !placements.iter().all(|proof| proof.current()) {
        return Err("lab_destination");
    }
    println!("both_project_receivers=true one_peer_callback_each=true");
    Ok(())
}

fn matches_occupant(row: &tsclient_rs::ClientInfo, slot: i32, uid: &str, room: Id) -> bool {
    row.id == slot
        && row.r#type == 0
        && row.uid.as_deref() == Some(uid)
        && row.channel_id == room.get()
}

fn observe_departure(left: &Client, right: &Client, room: Id) -> Arc<AtomicBool> {
    let seen = Arc::new(AtomicBool::new(false));
    let result = seen.clone();
    let uid = Zeroizing::new(left.uid());
    let slot = left.client_id();
    right.on_client_leave(Arc::new(move |event| {
        if let Event::ClientLeave(change) = event
            && change.id == slot
            && change.from_channel_id.is_none_or(|id| id == room.get())
            && change
                .previous
                .as_ref()
                .is_some_and(|row| matches_occupant(row, slot, &uid, room))
        {
            seen.store(true, Ordering::Release);
        }
    }));
    result
}

async fn leave(left: &mut Participant, observer: Option<&Client>, room: Id) -> (bool, bool) {
    let slot = left.0.client_id();
    let departure = observer.map(|client| (client, observe_departure(&left.0, client, room)));
    let closed_left = close(&mut left.0).await;
    let observed = if let Some((client, seen)) = departure {
        timeout(Duration::from_secs(2), async {
            while !seen.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .is_ok()
            && client.status() == ClientStatus::Connected
            && client.view_status() == ViewStatus::Live
            && client.channel_id() == room.get()
            && client.client(slot).is_none()
    } else {
        false
    };

    (closed_left, observed)
}

struct Reentry {
    uid: Zeroizing<String>,
    prior: u64,
    peer: u64,
    watch: Watch,
}

impl Reentry {
    // Only callback presence crosses the handler boundary. A quiet interval alone
    // says nothing about packet loss or audibility.
    fn start(left: &Client, right: &Client, watch: Watch) -> Self {
        for client in [left, right] {
            // The original text observers continue to latch late callbacks.
            let audio = watch.clone();
            client.on_voice_data(Arc::new(move |_| audio.unexpected()));
        }
        Self {
            uid: Zeroizing::new(left.uid()),
            prior: left.session(),
            peer: right.session(),
            watch,
        }
    }

    fn fresh(&self, own: u64, peer: u64, uid: &str) -> bool {
        self.prior != 0
            && self.peer != 0
            && self.prior.checked_add(1) == Some(own)
            && self.peer == peer
            && !uid.is_empty()
            && self.uid.as_str() == uid
            && !self.watch.gate.replayed()
    }

    async fn verify(
        &self,
        left: &mut Participant,
        right: &Placement<'_>,
        destination: &Destination,
        deadline: Deadline,
    ) -> Run {
        let room = destination.room;
        let observer = right.client();
        if observer.session() != self.peer
            || !alone(right, room, true)
            || self.watch.gate.replayed()
        {
            return Err("lab_reentry_scope");
        }
        // One deliberate re-entry on the existing client and exact resolver.
        // No reconnect option, loop or retry after a failed admission.
        let (client, handle, mute) = left;
        if Deadline::now() >= deadline || !self.watch.gate.begin_reentry() {
            return Err("lab_reentry_scope");
        }
        let placement = timeout_at(deadline, destination.welcome(client))
            .await
            .map_err(|_| "lab_reentry_deadline")??;
        let client = placement.client();
        if !self.fresh(client.session(), observer.session(), &client.uid())
            || !placement.current()
            || !right.current()
        {
            return Err("lab_reentry_identity");
        }
        // Rebuild project state with a fresh SDK session number. Its own
        // deadline handles mute expiry and still closes the admitted Control.
        state::admit(
            client,
            *handle,
            Elapsed(Instant::now()),
            mute,
            deadline,
            None,
        )
        .await?;
        let placements = [&placement, right];
        timeout_at(deadline, settle(placements, room))
            .await
            .map_err(|_| "lab_reentry_view")??;
        let revisions = [client.view_revision(), observer.view_revision()];
        timeout_at(deadline, tokio::time::sleep(Duration::from_millis(350)))
            .await
            .map_err(|_| "lab_reentry_deadline")?;
        if !self.fresh(client.session(), observer.session(), &client.uid())
            || !placements.iter().all(|proof| proof.current())
            || revisions != [client.view_revision(), observer.view_revision()]
        {
            return Err("lab_reentry_changed");
        }
        println!("fresh_reentry=true peer_saw_post_welcome_mute=true quiet_callback_window_ms=350");
        Ok(())
    }
}

pub(super) async fn run(mode: Mode, profile: Profile) -> Run {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(parse(io::stdin().lock(), mode, profile));
    });
    let Ok(Ok(Some(request))) = timeout(Duration::from_secs(3), rx).await else {
        return Err("lab_input");
    };
    #[cfg(feature = "lab-speech")]
    let tracks = if mode.speech() {
        Some(ts6_codec_probe::track::Track::pair().ok_or("speech_source")?)
    } else {
        None
    };
    let Request {
        destination,
        password,
    } = request;
    let make = || disposable(destination.target, password.clone()).ok_or("lab_identity");
    let mut left = make()?;
    let mut right = make()?;
    if left.1 == right.1 {
        return Err("lab_identity");
    }
    println!(
        "compatibility=tsclient-rs-0.4.0 lab=paired identity=disposable build=sdk_defaults independent_pin=false"
    );
    let deadline = Deadline::now() + Duration::from_secs(30);
    let room = destination.room;
    let prepared = timeout_at(deadline, prepare(&mut left, &mut right, &destination))
        .await
        .unwrap_or(Err("lab_deadline"));
    drop(password);
    let watch = Watch::default();
    // Keep all stage failures inside this block so they always reach leave().
    let result = async {
        let (left, right) = prepared.as_ref().map_err(|&stage| stage)?;
        let sides = [left, right];
        #[cfg(feature = "lab-speech")]
        if mode.speech() {
            let clients = sides.map(|side| side.placement.client());
            for c in clients {
                let cancel = watch.gate.clone();
                c.on_own_permissions_changed(Arc::new(move |_| cancel.permissions_changed()));
            }
            if mode == Mode::Conversation {
                let stamp = || clients.map(|c| (c.session(), c.client_id(), c.view_revision()));
                let original = stamp();
                let placements = sides.map(|side| &side.placement);
                windows_compat::lab_policy::approve_placed(placements, room)?;
                exchange(sides, room, deadline, &watch).await?;
                watch.before_speech(original, stamp(), deadline)?;
            }
            state::speech::run(sides, room, deadline, tracks, &watch).await?;
            return watch.ensure_quiet();
        }
        exchange(sides, room, deadline, &watch).await?;
        watch.ensure_quiet()
    }
    .await;
    let (reentry, observer) = match prepared {
        Ok((left, right)) => {
            let reentry = (mode.rejoin() && result.is_ok()).then(|| {
                Reentry::start(
                    left.placement.client(),
                    right.placement.client(),
                    watch.clone(),
                )
            });
            (reentry, Some(right.placement))
        }
        Err(_) => (None, None),
    };
    let watching = observer.as_ref().filter(|_| result.is_ok());
    let (closed_left, observed) = leave(&mut left, watching.map(Placement::client), room).await;
    let mut final_closed = closed_left;
    let mut reentry_result = Ok(());
    if let Some((check, observer)) = reentry.zip(watching)
        && closed_left
        && observed
    {
        reentry_result = check
            .verify(
                &mut left,
                observer,
                &destination,
                Deadline::now() + Duration::from_secs(15),
            )
            .await;
        let watching = reentry_result.is_ok().then(|| observer.client());
        let (closed, seen) = leave(&mut left, watching, room).await;
        final_closed = closed;
        println!("reentry_departure_observed={seen}");
        if reentry_result.is_ok() && !seen {
            reentry_result = Err("lab_reentry_departure")
        }
    }
    drop(observer);
    let closed_right = close(&mut right.0).await;
    println!(
        "both_local_closed={} first_departure_observed={observed} final_slot=unconfirmed",
        closed_left && final_closed && closed_right
    );
    result?;
    reentry_result?;
    if mode.rejoin() {
        watch.ensure_quiet()?;
    }
    if !closed_left || !final_closed || !closed_right || !observed {
        return Err("lab_cleanup");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_requires_both_headers_and_port_only() {
        for mode in [
            Mode::Chat,
            Mode::Rejoin,
            #[cfg(feature = "lab-speech")]
            Mode::Speech,
            #[cfg(feature = "lab-speech")]
            Mode::Conversation,
        ] {
            let header = mode.header();
            let record = format!("loopback-only-v1\n{header}\nexample\n1\n9987\nexample");
            let request = parse(record.as_bytes(), mode, Profile::LoopbackOnly).unwrap();
            assert_eq!(
                request.destination.target,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 9987))
            );
            assert!(parse(record.as_bytes(), mode, Profile::Direct).is_none());

            for invalid in [
                format!("{header}\nexample\n1\n9987\nexample"),
                format!("loopback-only-v1\n{header}\nexample\n1\n192.0.2.2:9987\nexample"),
                format!("loopback-only-v1\n{header}\nexample\n1\n127.0.0.1:9987\nexample"),
                format!("loopback-only-v1\n{header}\nexample\n1\n9987\n"),
                "loopback-only-v1\nmuted-default-observation-v1\nexample\n1\n9987\nexample".into(),
            ] {
                assert!(parse(invalid.as_bytes(), mode, Profile::LoopbackOnly).is_none());
            }
            let old_header = format!("{header}\nexample\n1\n127.0.0.1:9987\nexample");
            assert!(parse(old_header.as_bytes(), mode, Profile::Direct).is_none());
        }
    }

    #[test]
    fn conversation_is_a_separate_choice() {
        let flag = std::ffi::OsStr::new("--sdk-lab-conversation-once");
        let record=b"restricted-lab-chat-synthetic-plaintext-rejoin-v1\nexample\n1\n192.0.2.2:9987\nexample";
        for mode in [Mode::Chat, Mode::Rejoin] {
            assert!(parse(&record[..], mode, Profile::Direct).is_none());
        }
        #[cfg(not(feature = "lab-speech"))]
        assert!(Mode::from_flag(flag).is_none());
        #[cfg(feature = "lab-speech")]
        {
            let mode = Mode::from_flag(flag).unwrap();
            assert!(mode == Mode::Conversation && mode.speech() && mode.rejoin());
            assert!(parse(&record[..], mode, Profile::Direct).is_some());
            for other in [Mode::Chat, Mode::Rejoin, Mode::Speech] {
                assert!(parse(&record[..], other, Profile::Direct).is_none());
                let input = format!("{}\nexample\n1\n192.0.2.2:9987\nexample", other.header());
                assert!(parse(input.as_bytes(), mode, Profile::Direct).is_none());
                assert!(!(other.speech() && other.rejoin()));
            }
        }
    }

    #[cfg(feature = "lab-speech")]
    #[test]
    fn failed_chat_scope_cannot_arm_speech() {
        let original = [(1, 2, 3), (4, 5, 6)];
        let until = Deadline::now() + Duration::from_secs(5);
        let watch = Watch::default();
        assert!(watch.before_speech(original, original, until).is_ok());
        for changed in [
            [(2, 2, 3), original[1]],
            [original[0], (4, 7, 6)],
            [original[0], (4, 5, 7)],
        ] {
            assert!(watch.before_speech(original, changed, until).is_err());
        }
        assert!(
            watch
                .before_speech(original, original, Deadline::now())
                .is_err()
        );
        watch.gate.revoke();
        assert!(watch.before_speech(original, original, until).is_err());
        // Disconnect clears SDK permission state. That is not message replay.
        assert!(watch.ensure_quiet().is_ok());
    }

    #[test]
    fn late_text_invalidates_speech_and_reentry() {
        let watch = Watch::default();
        let copy = watch.clone();
        let check = Reentry {
            uid: Zeroizing::new("left".into()),
            prior: 1,
            peer: 2,
            watch: watch.clone(),
        };
        assert!(check.fresh(2, 2, "left"));
        copy.unexpected();
        assert!(!check.watch.gate.begin_reentry());
        assert!(watch.ensure_quiet().is_err());
        assert!(!check.fresh(2, 2, "left"));
        #[cfg(feature = "lab-speech")]
        assert!(!watch.gate.admit());
    }

    #[test]
    fn private_modes_do_not_overlap() {
        let speech = b"restricted-lab-synthetic-plaintext-v1\nexample\n1\n192.0.2.2:9987\nexample";
        for mode in [Mode::Chat, Mode::Rejoin] {
            assert!(parse(&speech[..], mode, Profile::Direct).is_none());
        }
        let flag = std::ffi::OsStr::new("--sdk-lab-voice-once");
        #[cfg(not(feature = "lab-speech"))]
        assert!(Mode::from_flag(flag).is_none());
        #[cfg(feature = "lab-speech")]
        {
            assert!(Mode::from_flag(flag) == Some(Mode::Speech));
            assert!(parse(&speech[..], Mode::Speech, Profile::Direct).is_some());
            for mode in [Mode::Chat, Mode::Rejoin] {
                assert!(
                    parse(
                        format!("{}\nexample\n1\n192.0.2.2:9987\nexample", mode.header())
                            .as_bytes(),
                        Mode::Speech,
                        Profile::Direct,
                    )
                    .is_none()
                );
            }
        }
        let scoped = b"restricted-lab-v1\nexample\n1\n192.0.2.2:9987\nexample";
        assert!(parse(&scoped[..], Mode::Chat, Profile::Direct).is_some());
        assert!(parse(&scoped[..], Mode::Rejoin, Profile::Direct).is_none());
        let extended = b"restricted-lab-rejoin-v1\nexample\n1\n192.0.2.2:9987\nexample";
        assert!(parse(&extended[..], Mode::Rejoin, Profile::Direct).is_some());
        assert!(parse(&extended[..], Mode::Chat, Profile::Direct).is_none());
        assert!(channel::input(&scoped[..], false).is_none());
        assert!(channel::input(&scoped[..], true).is_none());
        for prefix in [
            "",
            "1\npeer\nABCDEFGH\n",
            "restricted-lab-v1\n\n1\n",
            "restricted-lab-v1\nexample\n0\n",
        ] {
            assert!(
                parse(
                    format!("{prefix}192.0.2.2:9987\nexample").as_bytes(),
                    Mode::Chat,
                    Profile::Direct,
                )
                .is_none()
            );
        }
    }
    #[test]
    fn reentry_requires_one_fresh_session_and_no_observed_replay() {
        let check = Reentry {
            uid: Zeroizing::new("left".into()),
            prior: 2,
            peer: 1,
            watch: Watch::default(),
        };
        assert!(check.fresh(3, 1, "left"));
        for (own, peer, uid) in [
            (2, 1, "left"),
            (4, 1, "left"),
            (3, 2, "left"),
            (3, 1, "right"),
        ] {
            assert!(!check.fresh(own, peer, uid));
        }
        check.watch.unexpected();
        assert!(!check.fresh(3, 1, "left"));
    }
    #[test]
    fn second_login_requires_only_the_muted_test_member() {
        let me = tsclient_rs::ClientInfo {
            id: 7,
            uid: Some("left".into()),
            channel_id: 1,
            input_muted: Some(true),
            ..Default::default()
        };
        let mut other = me.clone();
        other.id = 8;
        other.uid = Some("other".into());
        let ready = |rows: &[tsclient_rs::ClientInfo]| sole_member(rows, 7, "left", Id::MIN, true);
        assert!(ready(std::slice::from_ref(&me)));
        assert!(!ready(&[]));
        assert!(!ready(std::slice::from_ref(&other)));
        assert!(!ready(&[me.clone(), other]));
        let mut waiting = me;
        for mute in [None, Some(false)] {
            waiting.input_muted = mute;
            let rows = std::slice::from_ref(&waiting);
            assert!(sole_member(rows, 7, "left", Id::MIN, false));
            assert!(!ready(rows));
        }
    }

    #[test]
    fn departure_requires_the_original_occupant_in_the_same_room() {
        let row = tsclient_rs::ClientInfo {
            id: 7,
            uid: Some("left".into()),
            channel_id: 1,
            ..Default::default()
        };
        assert!(matches_occupant(&row, 7, "left", Id::MIN));
        assert!(!matches_occupant(&row, 7, "other", Id::MIN));
        assert!(!matches_occupant(&row, 8, "left", Id::MIN));
        assert!(!matches_occupant(&row, 7, "left", Id::new(2).unwrap()));
    }
    #[tokio::test]
    async fn both_participants_must_be_ready() {
        let [a, b] = barrier();
        drop(a);
        assert!(b.wait().await.is_err());
        let [a, b] = barrier();
        let (left, right) = tokio::join!(a.wait(), b.wait());
        assert!(left.is_ok() && right.is_ok());
    }
}
