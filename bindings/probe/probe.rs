//! Synthetic binding experiment. Never package in a product build.
use std::num::NonZeroU64 as Id;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use ts6_bindings::{Batch, Context, Error, Session, Update};
use ts6_session::control::Control;
use ts6_session::ports::mock::{FakeClock, MockAudio, MockKey, MockTransport};
uniffi::setup_scaffolding!();

static LIVE: AtomicUsize = AtomicUsize::new(0);
static WAITS: AtomicUsize = AtomicUsize::new(0);

#[derive(uniffi::Object)]
pub struct Probe {
    session: Session<MockTransport, MockAudio, FakeClock>,
}
struct Waiting;
impl Drop for Waiting {
    fn drop(&mut self) {
        WAITS.fetch_sub(1, Ordering::SeqCst);
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(uniffi::Record)]
pub struct Page {
    pub revision: u64,
    pub channels: Vec<u64>,
    pub recovered_channel: Option<u64>,
    pub resync: bool,
    pub closed: bool,
}
#[uniffi::export]
pub fn live_probes() -> u64 {
    LIVE.load(Ordering::SeqCst) as u64
}
#[uniffi::export]
pub fn waiting() -> u64 {
    WAITS.load(Ordering::SeqCst) as u64
}

#[uniffi::export]
impl Probe {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        let id = |i| Id::new(i).expect("nonzero fixture id");
        let context = Context::new(id(1), id(2), id(3));
        let keys = MockKey {
            server: context.server,
            identity: context.identity,
            locked: false,
        };
        let control = Control::ready(
            context,
            id(4),
            &keys,
            MockTransport::default(),
            MockAudio::default(),
            FakeClock::default(),
        )
        .expect("synthetic ready");
        LIVE.fetch_add(1, Ordering::SeqCst);
        Arc::new(Self {
            session: Session::open(control),
        })
    }
    pub fn revision(&self) -> u64 {
        self.session.snapshot().revision
    }
    pub fn publish(&self, first: u64, count: u32) -> bool {
        if first == 0 || count > 10000 || first.checked_add(count.into()).is_none() {
            return false;
        }
        let ctx = self.session.snapshot().context;
        (first..first + u64::from(count)).all(|n| {
            self.session
                .update(
                    ctx,
                    n,
                    Update::Placement(Id::new(n).expect("nonzero channel")),
                )
                .is_ok()
        })
    }
    pub async fn read(&self, after: u64) -> Page {
        let mut cursor = self.session.snapshot().cursor();
        cursor.revision = after;
        let mut page = Page {
            revision: self.revision(),
            channels: vec![],
            recovered_channel: None,
            resync: false,
            closed: false,
        };
        match self.session.subscribe() {
            Ok(mut sub) => {
                WAITS.fetch_add(1, Ordering::SeqCst);
                let _guard = Waiting;
                match sub.next_batch(cursor, 32).await {
                    Ok(Batch::Delta { to, changes, .. }) => {
                        page.revision = to.revision;
                        page.channels = changes
                            .iter()
                            .map(|c| c.view.channel.map_or(0, Id::get))
                            .collect();
                    }
                    Ok(Batch::Resync) => {
                        page.resync = true;
                        let recovered = self.session.recover().snapshot;
                        page.revision = recovered.revision;
                        page.recovered_channel = recovered.view.channel.map(Id::get);
                    }
                    Err(Error::Closed) => page.closed = true,
                    Err(e) => panic!("unexpected read {e:?}"),
                }
            }
            Err(Error::Closed) => page.closed = true,
            Err(e) => panic!("unexpected subscriber {e:?}"),
        }
        page
    }
    pub async fn shutdown(&self) -> u64 {
        self.session.close().await.revision
    }
}
