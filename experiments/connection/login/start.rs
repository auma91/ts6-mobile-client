//! Nonshipping transition from a proof receipt to a queued clientinit.
//! The receipt grants neither peer trust nor permission to use an identity.

use super::{credential::ClientFields, udp::UdpPort, Current, Error, Login, Session};
use crate::flow::proof::Receipt;
use std::{cell::RefCell, net::SocketAddr, rc::Rc, time::Duration};
use ts6_command_frames::{
    acks::CommandsWithAcks,
    established::{Binding, Established},
};
use ts6_peer_proof::Ts6Self;
use ts6_session::transport::{
    client_init::SetupBinding,
    init1::{
        udp::{UdpProofHandoff, UdpSetupClock},
        ClientBuild,
    },
    Attempt, Authentication, Failure,
};
use zeroize::Zeroizing;

/// Keep in the same driver connection as the original handoff. Only the
/// receipt can supply the framing state, identity offset and self matcher.
pub struct Pending {
    origin: std::sync::Weak<()>,
    attempt: Attempt,
    local: SocketAddr,
    binding: Binding,
    deadline: Duration,
    commands: CommandsWithAcks,
    offset: u64,
    own: Ts6Self,
}

/// Explicit disclosures for this login. The build must be the authentic,
/// authorized build used for the opening.
pub struct Init<'a> {
    pub build: &'a ClientBuild<'a>,
    pub hardware_id: &'a str,
    pub nickname: &'a str,
    pub output_hardware: bool,
    pub default_channel: &'a str,
    pub metadata: &'a str,
    pub phonetic_nickname: &'a str,
}

pub type LiveLogin<'a> = Login<UdpPort<'a>, Box<dyn FnMut() -> Option<Current> + 'a>>;

/// Retain both on the serialized owner through welcome and room observation.
pub struct Started<'a> {
    pub login: LiveLogin<'a>,
    pub own: Ts6Self,
}

impl Pending {
    /// Before returning independent peer evidence from poll_peer, put the
    /// handoff in the connection's first slot and retain the rest alongside it.
    /// Supply the original local address, unique binding and absolute driver
    /// deadline on the opening clock. Never reuse an attempt or swap slots.
    pub fn from_receipt(
        receipt: Receipt<UdpSetupClock>,
        attempt: Attempt,
        local: SocketAddr,
        binding: Binding,
        deadline: Duration,
    ) -> Result<(UdpProofHandoff<UdpSetupClock>, Self), Failure> {
        if binding.epoch != attempt.epoch.get() {
            return Err(Failure::Stale);
        }
        let (handoff, commands, offset, own) = receipt.into_parts(attempt, binding.peer)?;
        let origin = handoff.origin();
        Ok((
            handoff,
            Self {
                origin,
                attempt,
                local,
                binding,
                deadline,
                commands,
                offset,
                own,
            },
        ))
    }

    /// Call once inside Backend::authenticate after UdpProofHandoff::take_verified_peer
    /// and actual identity exchange on this connection. Use that peer's one-use
    /// setup binding. Sample live authority and UdpSetupClock::elapsed() on
    /// every call, returning None on withdrawal or uncertainty. All callbacks
    /// must be bounded and synchronous. Only Login::step can send the request.
    pub fn start<'a>(
        self,
        handoff: UdpProofHandoff<UdpSetupClock>,
        (setup, auth): (SetupBinding, &Authentication),
        init: Init<'_>,
        current: impl FnMut() -> Option<Current> + 'a,
        authorize: impl FnOnce(&SetupBinding, &ClientBuild<'_>, &str) -> bool,
        provide_password: impl FnOnce(&Authentication) -> Option<Zeroizing<String>>,
    ) -> Result<Started<'a>, Error> {
        if !self.origin.ptr_eq(&handoff.origin()) || self.attempt != auth.context().into() {
            return Err(Error::Stale);
        }
        let current = shared_current(current);
        let port = UdpPort::from_proof(
            handoff,
            self.local,
            &setup,
            auth,
            self.binding,
            self.deadline,
            current.clone(),
        )?;
        let transport = Established::new(self.commands, self.binding, self.deadline, port)
            .map_err(Error::Transport)?;
        let session = Session {
            transport,
            binding: self.binding,
            setup,
            deadline: self.deadline,
        };
        let fields = ClientFields {
            nickname: init.nickname,
            output_hardware: init.output_hardware,
            default_channel: init.default_channel,
            metadata: init.metadata,
            key_offset: self.offset,
            phonetic_nickname: init.phonetic_nickname,
        };
        let login = LiveLogin::start_with_server_password(
            session,
            auth,
            init.build,
            init.hardware_id,
            Box::new(current),
            authorize,
            (fields, provide_password),
        )?;
        Ok(Started {
            login,
            own: self.own,
        })
    }
}

// Both guards must advance one sampler. Check time across alternating
// port and login calls too, without ever returning a cached Current.
fn shared_current(
    mut current: impl FnMut() -> Option<Current>,
) -> impl Fn() -> Option<Current> + Clone {
    let mut last = Duration::ZERO;
    let sample = Rc::new(RefCell::new(move || {
        let live = current()?;
        if live.now < last {
            return None;
        }
        last = live.now;
        Some(live)
    }));
    move || (sample.try_borrow_mut().ok()?)()
}
