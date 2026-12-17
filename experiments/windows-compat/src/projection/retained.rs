use super::{Active, DisplayName, Id, Member, MemberId, Projection, Room, project_view};
use crate::lab_policy::Placement;
use std::{collections::BTreeMap, mem};
use zeroize::Zeroizing;

/// Validated muted roster data for one SDK revision. Member IDs are scoped to
/// the attempt and the SDK identities stay inside the projector.
///
/// ```compile_fail
/// fn access_sdk(view: windows_compat::projection::RosterProjection<'_>) {
///     let _ = view.active.client;
/// }
/// ```
pub struct RosterProjection<'a> {
    active: Active<'a>,
    placement: &'a Placement<'a>,
    pub rooms: Vec<Room>,
    pub names: BTreeMap<Id, DisplayName>,
    pub members: Vec<Member>,
    pub local: MemberId,
    pub unavailable: usize,
    pub incomplete_room: bool,
}

impl RosterProjection<'_> {
    pub fn current(&self) -> bool {
        self.placement.current_muted_loopback() && self.active.current()
    }

    pub fn revision(&self) -> u64 {
        self.active.revision
    }

    pub fn channel(&self) -> Id {
        self.active.room
    }
}

/// Keep one projector for the lifetime of an admitted muted placement.
/// Create a fresh projector and discard the old roster on a new attempt.
pub struct RosterProjector<'a> {
    placement: &'a Placement<'a>,
    handle: Id,
    history: History,
}

impl<'a> RosterProjector<'a> {
    pub fn new(placement: &'a Placement<'a>, handle: Id) -> Self {
        Self {
            placement,
            handle,
            history: History::default(),
        }
    }

    /// Accept only a newer, live SDK view within the pinned muted placement.
    /// An error yields no publishable view. Admission and publication checks
    /// still belong to the caller.
    pub fn refresh(&mut self) -> Result<RosterProjection<'a>, &'static str> {
        let client = self.placement.client();
        let revision = client.view_revision();
        let mut refresh = self.history.begin(revision)?;
        if !self.placement.current_muted_loopback() {
            return Err("muted_placement");
        }
        let Projection {
            active,
            rooms,
            names,
            members,
            local,
            unavailable,
            incomplete_room,
            ..
        } = project_view(client, self.handle, revision, Some(&mut refresh))?;
        if !self.placement.current_muted_loopback() || !active.current() {
            return Err("unstable_view");
        }
        refresh.commit();
        Ok(RosterProjection {
            active,
            placement: self.placement,
            rooms,
            names,
            members,
            local,
            unavailable,
            incomplete_room,
        })
    }
}

type SlotBindings = BTreeMap<i32, (Zeroizing<String>, MemberId)>;

#[derive(Default)]
struct History {
    revision: Option<u64>,
    last_id: i64,
    slots: SlotBindings,
}

impl History {
    fn begin(&mut self, revision: u64) -> Result<Refresh<'_>, &'static str> {
        if self.revision.is_some_and(|last| revision <= last) {
            return Err("stale_view");
        }
        self.revision = Some(revision);
        // A rejected newer view breaks observation continuity. Keep the
        // watermark and ID counter, and only restore bindings on success.
        let previous = mem::take(&mut self.slots);
        Ok(Refresh {
            last_id: self.last_id,
            history: self,
            previous,
            slots: BTreeMap::new(),
        })
    }
}

pub(super) struct Refresh<'a> {
    history: &'a mut History,
    last_id: i64,
    previous: SlotBindings,
    slots: SlotBindings,
}

impl Refresh<'_> {
    pub(super) fn member(&mut self, slot: i32, uid: &str) -> Result<MemberId, &'static str> {
        let binding = match self.previous.remove(&slot) {
            Some(binding) if binding.0.as_str() == uid => binding,
            _ => {
                self.last_id = self.last_id.checked_add(1).ok_or("member_limit")?;
                let id = MemberId(Id::new(self.last_id as u64).ok_or("member_limit")?);
                (Zeroizing::new(uid.to_owned()), id)
            }
        };
        let id = binding.1;
        self.slots.insert(slot, binding);
        Ok(id)
    }

    fn commit(self) {
        self.history.last_id = self.last_id;
        self.history.slots = self.slots;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_MEMBERS, MAX_UID_BYTES, ProjectedMembers, project_members};
    use super::*;
    use tsclient_rs::ClientInfo;

    fn row(id: i32, uid: &str) -> ClientInfo {
        ClientInfo {
            id,
            channel_id: Id::MIN.get(),
            uid: Some(uid.into()),
            nickname: uid.into(),
            input_muted: Some(true),
            r#type: 0,
            ..Default::default()
        }
    }

    fn observe(
        history: &mut History,
        revision: u64,
        rows: impl Into<Vec<ClientInfo>>,
    ) -> Result<ProjectedMembers, &'static str> {
        let mut refresh = history.begin(revision)?;
        let view = project_members(
            rows.into(),
            1,
            Id::MIN,
            "local",
            &BTreeMap::from([(Id::MIN, DisplayName::new("Room").unwrap())]),
            Some(&mut refresh),
        )?;
        refresh.commit();
        Ok(view)
    }

    #[test]
    fn retained_roster_preserves_ids_across_reorder() {
        let mut history = History::default();
        let [local, peer] = [row(1, "local"), row(2, "peer")];
        let first = observe(&mut history, 3, [local.clone(), peer.clone()]).unwrap();
        let next = observe(&mut history, 4, [peer, local]).unwrap();

        assert_eq!(next.local, first.local);
        assert_eq!(
            next.members,
            [first.members[1].clone(), first.members[0].clone()]
        );
    }

    #[test]
    fn retained_roster_retires_ids_on_replacement_and_leave() {
        let mut history = History::default();
        let [local, peer] = [row(1, "local"), row(2, "peer")];
        let first = observe(&mut history, 1, [local.clone(), peer.clone()]).unwrap();
        let next = observe(&mut history, 2, [local.clone(), row(2, "replacement")]).unwrap();
        let empty = observe(&mut history, 3, [local.clone()]).unwrap();
        assert_eq!(empty.members.len(), 1);
        assert_eq!(history.slots.len(), 1);
        let returned = observe(&mut history, 4, [local, peer]).unwrap();

        assert!(next.members[1].id > first.members[1].id);
        assert!(returned.members[1].id > next.members[1].id);
        assert_eq!(returned.local, first.local);
    }

    #[test]
    fn retained_roster_rejects_stale_revisions_without_changing_bindings() {
        let mut history = History::default();
        let [local, peer] = [row(1, "local"), row(2, "peer")];
        let first = observe(&mut history, 5, [local.clone(), peer.clone()]).unwrap();
        for revision in [4, 5] {
            assert_eq!(
                observe(
                    &mut history,
                    revision,
                    [local.clone(), row(2, "replacement")]
                )
                .err(),
                Some("stale_view")
            );
        }
        let next = observe(&mut history, 6, [local, peer]).unwrap();
        assert_eq!(next.members, first.members);
    }

    #[test]
    fn retained_roster_rejects_missing_or_inconsistent_self() {
        let mut history = History::default();
        let [local, peer] = [row(1, "local"), row(2, "peer")];
        let first = observe(&mut history, 1, [local.clone(), peer.clone()]).unwrap();
        assert_eq!(
            observe(&mut history, 2, [peer.clone()]).err(),
            Some("self_absent")
        );
        let bad_local = [
            ClientInfo {
                channel_id: 2,
                ..local.clone()
            },
            ClientInfo {
                uid: None,
                ..local.clone()
            },
            ClientInfo {
                input_muted: Some(false),
                ..local.clone()
            },
            row(1, "replacement"),
        ];
        for (revision, bad) in (3..).zip(bad_local) {
            assert_eq!(
                observe(&mut history, revision, [bad]).err(),
                Some("sdk_self")
            );
        }
        let resumed = observe(&mut history, 7, [local, peer]).unwrap();
        assert!(resumed.local > first.local);
        assert!(resumed.members[1].id > first.members[1].id);
    }

    #[test]
    fn retained_roster_rejects_excess_rows_uids_and_handles() {
        let mut history = History::default();
        let local = row(1, "local");
        let query = ClientInfo {
            r#type: 1,
            ..row(2, "query")
        };
        let mut rows = vec![query; MAX_MEMBERS];
        rows.push(local.clone());
        assert_eq!(observe(&mut history, 1, rows).err(), Some("member_limit"));
        let oversized = row(2, &"a".repeat(MAX_UID_BYTES + 1));
        assert_eq!(
            observe(&mut history, 2, [local.clone(), oversized]).err(),
            Some("uid_limit")
        );
        history.last_id = i64::MAX;
        assert_eq!(
            observe(&mut history, 3, [local]).err(),
            Some("member_limit")
        );
    }

    #[test]
    fn retained_roster_leaves_one_shot_order_and_self_fallback_intact() {
        let local = ClientInfo {
            uid: None,
            ..row(1, "local")
        };
        let view = project_members(
            vec![row(2, "peer"), local],
            1,
            Id::MIN,
            "local",
            &BTreeMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(view.members[0].id, MemberId(Id::MIN));
        assert_eq!(view.local.0.get(), 2);
    }
}
