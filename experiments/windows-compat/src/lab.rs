//! Unattended channel check in an operator-confirmed restricted test room.
//! Never reached from regular login. No room moves, device I/O or retries.
use super::*;
use std::sync::atomic::AtomicBool;
use tokio::{
    sync::oneshot,
    time::{Instant as Deadline, timeout_at},
};
use windows_compat::lab_text::{ConfirmedAudience, Member, Pair};

type Id = NonZeroU64;
type Participant = (Client, Id, Mute);
struct Request {
    server: Zeroizing<String>,
    room: Id,
    target: SocketAddr,
    password: Zeroizing<String>,
}

// Private pipe only. The operator confirms access restrictions independently.
// The expected virtual server ID checks placement after the SDK handshake.
// It cannot replace a shipping pre-credential pin.
fn parse(input: impl Read) -> Option<Request> {
    let mut bytes = Zeroizing::new(String::with_capacity(2305));
    input.take(2305).read_to_string(&mut bytes).ok()?;
    if bytes.len() > 2304 {
        return None;
    }
    let mut fields = bytes.splitn(4, '\n');
    if fields.next()? != "restricted-lab-v1" {
        return None;
    }
    let server = fields.next()?;
    if server.is_empty() || server.len() > 128 || !server.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let room = fields.next()?.parse::<Id>().ok()?;
    let (target, password) = read(fields.next()?.as_bytes())?;
    Some(Request {
        server: Zeroizing::new(server.to_owned()),
        room,
        target,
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
    ready: Ready,
    body: Zeroizing<String>,
}
impl Step<'_> {
    pub(super) async fn ready(self) -> Result<Zeroizing<String>, &'static str> {
        self.ready.wait().await?;
        Ok(self.body)
    }
}

async fn connect(side: &mut Participant, request: &Request) -> Run {
    let (client, _, mute) = side;
    welcome(client).await?;
    if client.channel_id() != request.room.get()
        || !client
            .server_info()
            .is_some_and(|s| s.unique_identifier == request.server.as_str())
    {
        return Err("lab_destination");
    }
    mute.observe(client, client.client_id(), request.room).await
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
async fn settle(left: &Client, right: &Client, room: Id) -> Run {
    let uids = [Zeroizing::new(left.uid()), Zeroizing::new(right.uid())];
    if uids[0].is_empty() || uids[1].is_empty() || uids[0] == uids[1] {
        return Err("lab_identity");
    }
    loop {
        for c in [left, right] {
            if c.status() != ClientStatus::Connected
                || c.view_status() != ViewStatus::Live
                || c.channel_id() != room.get()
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

async fn exchange(left: &Participant, right: &Participant, room: Id, deadline: Deadline) -> Run {
    let clients = [&left.0, &right.0];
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
    let pair = Pair::bind(clients, &audience, deadline.into_std()).map_err(|_| "lab_bind")?;
    let [a, b] = barrier();
    let plan = |me: usize, ready| {
        channel::Plan::paired(
            room,
            ids[1 - me].to_string(),
            words[1 - me].to_string(),
            Step {
                pair: &pair,
                ready,
                body: words[me].clone(),
            },
        )
    };
    let clock = Elapsed(Instant::now());
    // Always drive both owners through Control::close, even on a failed leg.
    let (one, two) = tokio::join!(
        state::admit(&left.0, left.1, clock, &left.2, deadline, Some(plan(0, a))),
        state::admit(
            &right.0,
            right.1,
            clock,
            &right.2,
            deadline,
            Some(plan(1, b))
        )
    );
    one?;
    two?;
    timeout_at(deadline, pair.finish())
        .await
        .map_err(|_| "lab_deadline")?
        .map_err(|_| "lab_observation")?;
    println!("both_project_receivers=true one_peer_callback_each=true");
    Ok(())
}

fn departed(row: &tsclient_rs::ClientInfo, slot: i32, uid: &str, room: Id) -> bool {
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
                .is_some_and(|row| departed(row, slot, &uid, room))
        {
            seen.store(true, Ordering::Release);
        }
    }));
    result
}

pub(super) async fn run() -> Run {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(parse(io::stdin().lock()));
    });
    let Ok(Ok(Some(request))) = timeout(Duration::from_secs(3), rx).await else {
        return Err("lab_input");
    };
    let make = || disposable(request.target, request.password.clone()).ok_or("lab_identity");
    let mut left = make()?;
    let mut right = make()?;
    if left.1 == right.1 {
        return Err("lab_identity");
    }
    println!(
        "compatibility=tsclient-rs-0.4.0 lab=paired identity=disposable build=sdk_defaults independent_pin=false"
    );
    let deadline = Deadline::now() + Duration::from_secs(30);
    let room = request.room;
    let prepared = timeout_at(deadline, async {
        connect(&mut left, &request).await?;
        connect(&mut right, &request).await?;
        settle(&left.0, &right.0, room).await
    })
    .await
    .unwrap_or(Err("lab_deadline"));
    drop(request);
    let result = match prepared {
        Ok(()) => exchange(&left, &right, room, deadline).await,
        Err(e) => Err(e),
    };
    let slot = left.0.client_id();
    let departure = result
        .is_ok()
        .then(|| observe_departure(&left.0, &right.0, room));
    let closed_left = close(&mut left.0).await;
    let observed = if let Some(seen) = departure {
        timeout(Duration::from_secs(2), async {
            while !seen.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .is_ok()
            && right.0.status() == ClientStatus::Connected
            && right.0.view_status() == ViewStatus::Live
            && right.0.channel_id() == room.get()
            && right.0.client(slot).is_none()
    } else {
        false
    };
    let closed_right = close(&mut right.0).await;
    println!(
        "both_local_closed={} first_departure_observed={observed} final_slot=unconfirmed",
        closed_left && closed_right
    );
    result?;
    if !closed_left || !closed_right || !observed {
        return Err("lab_cleanup");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_modes_do_not_overlap() {
        let scoped = b"restricted-lab-v1\nexample\n1\n192.0.2.2:9987\nexample";
        assert!(parse(&scoped[..]).is_some());
        assert!(channel::input(&scoped[..], false).is_none());
        assert!(channel::input(&scoped[..], true).is_none());
        for prefix in [
            "",
            "1\npeer\nABCDEFGH\n",
            "restricted-lab-v1\n\n1\n",
            "restricted-lab-v1\nexample\n0\n",
        ] {
            assert!(parse(format!("{prefix}192.0.2.2:9987\nexample").as_bytes()).is_none());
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
        assert!(departed(&row, 7, "left", Id::MIN));
        assert!(!departed(&row, 7, "other", Id::MIN));
        assert!(!departed(&row, 8, "left", Id::MIN));
        assert!(!departed(&row, 7, "left", Id::new(2).unwrap()));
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
