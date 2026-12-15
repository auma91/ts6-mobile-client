# Connecting directly and proving feature coverage

The mobile app is a client. It must work without installing anything on the server or keeping a PC online. The official desktop client is a reference peer in the lab. No production service depends on it.

## First connection

1. Resolve an explicit host and port or use the [TeamSpeak SRV conventions](https://support.teamspeak.com/hc/en-us/articles/360002711418-Does-TeamSpeak-3-support-DNS-SRV-records) for a hostname. Preserve explicit ports. No public nickname lookup without consent. The [classic defaults](https://support.teamspeak.com/hc/en-us/articles/360002712257-Which-ports-does-the-TeamSpeak-3-server-use) are UDP 9987 for voice and client traffic and TCP 30033 for file transfers. Discover the actual service first.
2. Select a dedicated test identity or create a local keypair. A server password admits the connection. The identity is how the server recognizes a returning member. A channel password is separate. Keep the private key on device. Do not use ServerQuery credentials.
3. In Rust, start with a pinned [ReSpeak adapter](https://github.com/ReSpeak/tsclientlib/blob/master/tsclientlib/src/lib.rs) behind the session contract. Inspect client version metadata first. Drive the connection continuously, verify available server identity, negotiate the session and submit the nickname and required credentials through the protocol. Test wrong password, changed trust, security level, timeout and cancel. No automatic password retries. If a build rejects the adapter, record the failing stage and compare with desktop on the same server. Change the adapter without rewriting the native UI.
4. Synchronize channels, visible participants, permissions and the user's actual location. Start muted, including when the server places users into a default channel. Wait for confirmed moves. Compare a two-way text exchange and a short Opus call with a stock peer. Close and reconnect with the same test identity and verify group continuity.
5. Test files, media, account services and advanced capabilities separately. Never conclude that a successful login proves any one of them. A permission denial only establishes what this identity can do in this context.

**Connection regressions.** Apply the [Soundstage findings](research.md#soundstage-and-the-ts6-protocol-library) at the Rust boundary. Treat a socket opening, authentication and a synchronized room list as separate steps. Cancel once in each step and during reconnect backoff. A late response must never revive the old attempt. Confirm the server releases the slot. If subscriptions are restricted, keep the confirmed current room usable and label the rest unknown. Test a forced move while sending a private reply, a room message and a file. The [offline regressions](../crates/session/tests/connection.rs) check scope and repeated loss. Repeat with a real receiver before claiming delivery or audio privacy.

**Private lab.** Use local runtime input for the endpoint, port and server password. Keep all three out of examples, logs, fixtures, issue bodies and CI. A local ignored file can supply them once a test runner supports it. Default tests must be offline. Do not experiment on unrelated members. For destructive moderation and permission cases use disposable participants and an isolated lab.

## Keeping up with desktop

Reference checked December 14, 2026 — [desktop 6.0.0-beta5.3](https://community.teamspeak.com/t/teamspeak-6-0-0-beta5-3-quality-of-life-hotfix/66024) and [server 6.0.0-beta15](https://community.teamspeak.com/t/ts6-server-beta-v6-0-0-beta15/66015). These are upstream versions, not a claim about the installed binary or any particular deployment. Recheck [downloads](https://www.teamspeak.com/en/downloads/) and [server releases](https://github.com/teamspeak/teamspeak6-server/releases) at each candidate and after upstream updates. Preserve previous passing versions for regression tests.

Build the inventory from the actual desktop menus, settings, context actions, keyboard actions, account states and release deltas. Exercise each role, server type, failure state and direction. Compare desktop-to-desktop first, then desktop-to-mobile, mobile-to-desktop and mobile-to-mobile. Match the result visible to a second participant, including after reconnect. Record per operation and version pair in the release evidence:

```text
operation | desktop / server / hosting | role | platform / OS | preconditions
desktop outcome | mobile action | peer outcome | status | test / artifact | limitation
```

Use **unverified**, **verified equivalent**, **verified mobile adaptation**, **external limitation** or **defect**. An adaptation must preserve the user outcome. A saved local draft cannot pass offline delivery. A file upload cannot pass screen sharing. For a limitation name the external dependency, observed failure, alternatives tried and retest trigger. A missing implementation is a defect or unverified. Never classify it as a platform limit. Reopen affected results when a service, version, codec or permission changes.

## Coverage targets

| Family | Required desktop and mobile outcomes | Proof of completion |
| --- | --- | --- |
| Access and presence | Bookmarks and folders, invite links, nickname and identity management, server password, subscriptions, status, away, group badges, simultaneous servers with one deliberate transmit target | Rejoin with preserved access. Switch while speaking with no cross-server audio or chat |
| Channel administration | Tree, drag or Move, create/edit/delete, channel types, passwords, talk power, groups, priority speaker, moderation, bans, privilege keys, permission editor and reports | Verify authorized operations and denials against a second identity. Confirm durable changes after reconnect |
| Voice and recording | Activation, PTT, routing, per-person gain, whisper lists, channel commander, notifications, hotkey equivalents, supported codecs, recording with consent and visible indicators, multitrack where supported | Receiver confirms intended audience only. Test interruption, lost focus and lock. Verify track separation and deletion |
| Chat and files | Server, channel, private and account threads, pokes, links, mentions, unread, safe formatting, search, drafts, attachments, previews, transfer manager, cancel/resume, quotas, channel vs Community storage | Assert message scope, file digest, denial and restart behavior. Compare the same conversation on desktop |
| Calls and sharing | Discovery, invitations, direct calls, screen, camera, system or selected-app audio, simultaneous streams, focus, picture-in-picture, quality selection, screen rotation and stop | Verify viewing and publishing independently. Record stock-peer decoding, actual resolution, audio, audience, teardown and privacy |
| Account services | myTeamSpeak, contacts, presence, offline delivery, history, sync, Communities, account security and notification delivery | Verify sign-in and second-device behavior only through available existing services. A direct server login cannot certify these |
| Discord-style interaction | Server rail, quick switcher, inbox, grouped conversations, voice preview, movable stage, member inspector, reply, reactions, expressive media, emoji, local profile customization and granular notification preferences | Verify native gestures and accessible alternatives. Distinguish device-only, server-visible and cross-device effects in the UI |

The [Foundation III update](https://community.teamspeak.com/t/teamspeak-6-0-0-beta5-foundation-iii-update/65513) includes direct calls, multitrack recording and stream presentation. Desktop-specific methods can change on a phone. Replace a global keyboard shortcut with a supported headset or visible native action. Replace a popout with a movable stage. For features such as threads, edits, pins, custom emoji, persistent history or reactions, test what the existing service stores and what stock recipients see. Offer clearly labeled local bookmarks, drafts, quoted text and Unicode where useful. Never send hidden metadata, silently publish attachments to a third party or create a private mobile-only chat protocol.

## Screen sharing path

Compare two stock peers in a private room and observe stream announcement, permissions, viewer join and departure, supported formats, network requirements and termination. Identify the actual signaling and transport before selecting a media stack. A WebRTC notice or working local capture alone is insufficient. Receive a controlled pattern and validate orientation, motion and audio first. Then send the same pattern through the negotiated path. Finally substitute native capture and verify foreground, background, revoke and stop on real devices. Measure loss, resource use and voice quality under contention. If a connection needs a service that is unavailable, explain the limitation and continue voice independently.

### Silent video check

The [SDK's experimental notes](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/docs/streams.md#L12-L23) describe a peer-to-peer stream capability and WebRTC signaling. Treat this as a hypothesis for the exact builds under test. Verify the capability against a stock pair and a TS3 negative control. Do not offer sharing on unsupported connections.

In the authorized lab, start with microphone permission denied and device audio off. Compare a video-only offer with one containing an inactive audio section and no audio track. [Soundstage uses the latter](https://github.com/bderkhan/soundstage-ts6/blob/c9216c6a15267878515ff2d41d02222500177930/ui/streams.js#L48-L62). [One desktop beta reportedly needed an audio section](https://github.com/HoneyBBQ/teamspeak-js/blob/bbf22d8bc5323c33399cc71fb2e076588b757323/docs/streams.md#L181-L192). Record the response, first decoded moving frame, continued motion and clean viewer departure for each variant. Require zero microphone or device audio capture and zero outgoing audio media on the share. Never enable audio to make video work. A timeout must release the viewer slot and allow a fresh attempt.
