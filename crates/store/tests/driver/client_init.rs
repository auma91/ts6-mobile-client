use super::{unlocked, verify, Authentication, Driver, Failure, Lab};
use crate::{context, id, Cell, FixedClock, Scope};
use ts6_session::transport::{
    client_init::{self, ClientInput, SetupBinding},
    init1::{ClientBuild, MobileOs},
    PeerFingerprint,
};

pub(super) struct Probe {
    binding: Cell<Option<SetupBinding>>,
    pin: PeerFingerprint,
    approvals: Cell<usize>,
    disclosures: Cell<usize>,
    commands: Cell<usize>,
}

impl Probe {
    pub(super) fn encode(&self, authentication: &Authentication) -> Result<(), Failure> {
        let binding = self.binding.take().expect("clientinit setup binding");
        let build = ClientBuild::loopback_fixture(MobileOs::Android, "Fixture Mobile", &[1; 64], 7)
            .unwrap();
        client_init::encode(
            authentication,
            (binding, || Some(client_init::LiveSetup {
                context: authentication.context(),
                token: authentication.token(),
                fingerprint: self.pin,
                endpoint: super::endpoint(),
            })),
            &build,
            "fixture/app",
            |setup, build, identifier| {
                self.approvals.set(self.approvals.get() + 1);
                setup.context() == authentication.context()
                    && setup.matches(authentication.token())
                    && setup.fingerprint() == self.pin
                    && build.platform() == MobileOs::Android
                    && build.version() == "Fixture Mobile"
                    && build.signature() == &[1; 64]
                    && identifier == "fixture/app"
            },
            |identity| {
                assert!(std::ptr::eq(identity, authentication));
                assert_eq!(identity.handle(), id(31));
                self.disclosures.set(self.disclosures.get() + 1);
                Ok(ClientInput {
                    nickname: "Fixture User",
                    output_hardware: true,
                    default_channel: "",
                    server_password: None,
                    metadata: "",
                    key_offset: 17,
                    phonetic_nickname: "",
                })
            },
            |command| {
                assert_eq!(
                    command,
                    format!(
                        concat!(
                            r"clientinit client_nickname=Fixture\sUser client_version=Fixture\sMobile ",
                            r"client_platform=Android client_input_hardware=0 client_output_hardware=1 ",
                            r"client_default_channel= client_default_channel_password= ",
                            r"client_server_password= client_meta_data= client_version_sign={}AQ== ",
                            r"client_key_offset=17 client_nickname_phonetic= client_default_token= hwid=fixture\/app"
                        ),
                        "AQEB".repeat(21)
                    )
                );
                self.commands.set(self.commands.get() + 1);
            },
        )
        .map_err(|error| match error {
            client_init::Error::StaleSetup => Failure::Stale,
            _ => Failure::Protocol,
        })
    }

    fn calls(&self) -> (usize, usize, usize) {
        (
            self.approvals.get(),
            self.disclosures.get(),
            self.commands.get(),
        )
    }
}

#[test]
fn store_pin_gates_clientinit_in_backend_authenticate() {
    let (store, platform) = unlocked();
    let candidate = context(1);
    let scope = Scope::new(candidate.server, candidate.identity);
    let lab = Lab {
        client_init: Some(Probe {
            binding: Cell::new(None),
            pin: store.pinned_peer(scope).unwrap().unwrap(),
            approvals: Cell::new(0),
            disclosures: Cell::new(0),
            commands: Cell::new(0),
        }),
        ..Lab::default()
    };
    let probe = lab.client_init.as_ref().unwrap();

    lab.fingerprint.set(2);
    let mut changed = Driver::new(&lab, FixedClock);
    verify(&mut changed, candidate);
    let mut evidence = changed.take_verified_peer(candidate).unwrap();
    probe.binding.set(evidence.take_client_init_binding());
    let duplicate = evidence.take_client_init_binding();
    assert!(duplicate.is_none(), "second binding must be impossible");
    let keys = store.connection_keys(evidence, &platform);
    assert_eq!(
        changed.authenticate(candidate, &keys),
        Err(Failure::TrustChanged)
    );
    assert!(platform.calls.borrow().is_empty());
    assert_eq!(lab.authentications.get(), 0);
    assert_eq!(probe.calls(), (0, 0, 0));
    assert!(probe.binding.take().is_some());

    lab.fingerprint.set(1);
    let mut fresh = Driver::new(&lab, FixedClock);
    verify(&mut fresh, candidate);
    let mut evidence = fresh.take_verified_peer(candidate).unwrap();
    probe.binding.set(evidence.take_client_init_binding());
    let duplicate = evidence.take_client_init_binding();
    assert!(duplicate.is_none(), "second binding must be impossible");
    let keys = store.connection_keys(evidence, &platform);
    fresh.authenticate(candidate, &keys).unwrap();
    assert!(*platform.calls.borrow() == [scope]);
    assert_eq!(lab.authentications.get(), 1);
    assert_eq!(probe.calls(), (1, 1, 1));
    assert!(probe.binding.take().is_none());
}
