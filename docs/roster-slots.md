# Roster slots for incoming voice and channel text

An authenticated connection can reuse a TeamSpeak client slot. A completed `notifycliententerview` batch binds each non-query slot to its scoped `MemberId` and original decoded server UID. The roster publishes those bindings with the member rows after the complete view passes identity, placement, and occupancy checks. The existing command, batch, and row limits also bound binding storage. Query slots count toward duplicate checks and row limits.

Associate incoming events with the exact `Stamp` of the completed view that was authoritative when the adapter serialized the event. Preserve the full Control cursor and roster sequence through queues. For voice or channel text, call `Roster::resolve_slot` with live Control, that original stamp, and the incoming slot. A successful result supplies the member row and the decoded UID for transport identity checks. Apply the receive path's room and sender checks before accepting the event. Drop events with unresolved slots.

A healthy roster read can advance its Control cursor across unrelated updates. A slot binding still requires the original stamp. Room changes, tree invalidation, or a Control history gap make the view ineligible. An accepted roster delta or manual replacement supplies no slot evidence. A failed newer in-scope observation that invalidates membership also invalidates its bindings. A fresh completed enter view can bind a reused slot at its own stamp. After reconnect, use a fresh roster for the newly admitted Control context.

The UID is available through individual lookups for immediate use in the session. Keep it out of logs, debug output, and persisted state.
