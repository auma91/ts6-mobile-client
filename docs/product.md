# Product requirements · approved December 14, 2026

Deliver a complete daily-use mobile client. Implement every feasible TeamSpeak desktop workflow and the broadest practical set of Discord-style communication and personalization features on existing infrastructure. Build the client only. No new server software, mandatory plugin, bot, desktop companion or project-hosted relay. Mock screens and prototypes are internal test tools.

**Promise** — Open an existing TeamSpeak server, find your people, listen or talk, exchange messages and share a screen when supported. Keep the app free to use and inspect. Bring the same identity and permissions people rely on to a native phone and tablet experience.

**Audience** — A returning member with an established identity, a newcomer with a server address, a group coordinating by voice while gaming, and a moderator responding to a disruption. iPhone and iPad define the experience. Android is a supported product and the first executable proof on Windows. No Apple implementation, compilation, integration or device claims until the Mac phase.

## What success feels like

- A member can connect by address, verify the server, reuse a bookmark and retain group access after relaunch. A wrong password, invalid identity or changed server yields a recoverable, specific explanation.
- A newcomer can find an occupied channel, join muted, identify the speaker and return from chat without losing audio. A supplied identity can be restored safely before joining. No microphone permission is needed to browse or listen.
- A group can chat without sending to the wrong room, lower one loud participant, switch output, send a file where allowed and move between the stage and the channel tree. A presenter can show the screen without accidentally sharing device audio, then stop without ending voice.
- A moderator can see meaningful permissions, request or grant talk power as authorized, move or remove a disruptive member and see the real server response. A denied operation never appears successful.

Measure these outcomes through [observed tasks](verification.md), without a tracking backend. See [design](../DESIGN.md) and [protocol evidence](research.md).

## Android lab evidence

On December 16, 2026, separate experimental Android builds on an API 37 x86_64 emulator used the Rust engine with an isolated local TS6 beta15 server. The ordinary preview uses sample data.

- [Muted entry and reconnect](https://github.com/auma91/ts6-mobile-client/issues/10#issuecomment-7795667135) showed the current channel and own placement. Stop cleared the roster before a fresh connection.
- [Two-way channel chat](https://github.com/auma91/ts6-mobile-client/issues/12#issuecomment-7797592706) delivered distinct messages in each direction between Android and a Windows Rust peer.
- [Generated speech](https://github.com/auma91/ts6-mobile-client/issues/13#issuecomment-7799065398) passed in both directions. Windows consumed all 228 frames. Android matched the expected phrase’s energy envelope and verified at least 216 of 227 expected frames. Both sides released push-to-talk and restored mute.

These results apply to the individual test builds. Physical audio, stock-client interoperability, TS3 and release readiness require separate [verification](verification.md).

## Feature and compatibility matrix

**Core** marks the first integrated milestone. **Media** has independent watch and publish gates. **Parity** is required wherever feasible. **Conditional** requires an explicit test of service access, device support or peer behavior. These categories sequence engineering. They do not narrow the full release. Apply the [coverage review](compatibility.md) to every category.

| Workflow | TS3 server / legacy path | TS6 target | Free product treatment |
| --- | --- | --- | --- |
| Addresses, bookmarks, recent, passwords, security level, identity create/import/export | Core, explicit host/port, DNS/SRV | Repeat core on a compatible build | Encrypted backup, visible trust changes. Nickname lookup opt-in |
| Tree, subscriptions, occupants, passworded move, reconnect, server notices | Core | Verify each operation again | Nested sections, find people, settings per bookmark |
| Voice | Core Opus send/receive, gain, per-user volume, mute, deafen, PTT and activation | Repeat including denial and routing | Adaptive jitter, loss recovery and optional processing. Honor negotiated channel codec. Disclose unsupported codecs |
| Server, current channel and online private messages, poke, unread | Core, respect membership and visibility | Repeat legacy scopes | Local recents, search, Unicode emoji, favorites, drafts. No invented cross-channel read or delivery state |
| Channel files and icons | Core list/upload/download/cancel where classic transfers work | Test classic separately. Community storage conditional | Show progress, quota, failed transfers, safe save and retry. Resume only if verified |
| Groups, talk power, member actions | Core display, request/grant, move and kick where permitted | Repeat core | Explain permission failure. Ban management, channel editing, privilege keys and full permission editor are parity |
| Profile and expression | Core nick, group display, local profiles and theme | Test server-visible avatar and description edits separately | Free banners, colors, density, local sounds and emoji shortcuts. No implication other clients see local flair |
| Watch screen and share screen | No TS3 guarantee | Media, test both directions with stock desktop | Auto quality, manual supported options, pin, fullscreen, visible stop and optional device audio. No app-imposed premium limit |
| Camera, multiple streams, reactions, custom emoji packs | No assumed wire support | Conditional per media type and recipient | Offer supported controls. Local replacements must preview as actual text before sending |
| Whispers, commander, priority speakers, channel admin, multi-server connections, transfers resume, reports, recording | Parity per feature and consent | Retest scope and privileges | Single foreground server initially. Do not fake whispers with channel audio or silently record |
| myTeamSpeak sync, global contacts, offline messaging, Communities, synchronized history, direct calls | Outside legacy connection | Conditional on service rights, authentication and interoperability | Distinguish a server PM from an account DM. No scraping, central account clone or push promise |
| Notifications, accessibility and tablet layout | Core while connected and permitted | Same | Local notifications with private defaults, keyboard navigation, screen readers, split layouts. Show suspended status |

All shipped features are standard. No ads, subscription, cosmetic store, boosts, tracking, required proxy, artificial bitrate, duration or file caps. Server rules, safety bounds, device performance, network conditions and service terms still apply. Never substitute an external file host for failed transfers. No promises about third-party server fees.

## Decision and delivery path

The owner approved the native direction, scope, compact illustrated night design, [architecture](architecture.md), Apache-2.0 for original code and [quality bar](verification.md) in the Astra planning session. Use the [engineering handoff](sessions.md) to continue. Independent engineering review remains a separate gate.

**Windows → handoff → Mac.** Establish Rust contracts and synthetic scenarios first. Prioritize real server entry, chat and voice in the Rust client. Keep the existing Android preview frozen through the [live proof](pstack-routing.md#windows-worker-pool). Integrate a daily-use Android client, target a signed candidate on physical hardware, then transfer reproducible evidence. If hardware, access or media blocks a candidate, keep a named preview as a recovery point and continue independent Windows work. Switch to Mac only after verifying [shared engine handoff readiness](verification.md#shared-engine-handoff-readiness) and recording the evidence on [#2](https://github.com/auma91/ts6-mobile-client/issues/2). Use the same contracts on Mac for native phone and tablet implementation, review and polish.

Screen sharing belongs in the primary experience. Watching and broadcasting with stock TS6 are required for a full release. A core build is an internal checkpoint. Release candidates must also close the desktop and Discord workflow coverage review. If a major capability has no viable path, document the evidence and bring the product tradeoff to the owner. Continue independent work.

The [existing GitHub Project](https://github.com/users/auma91/projects/4) owns scheduling, assignment and dependencies. [Backlog conventions](../BACKLOG.md) apply. Resolve ordinary engineering details within the agreed gates. Bring back changes affecting user experience, product scope, licensing, privacy, platform support or operating cost.
