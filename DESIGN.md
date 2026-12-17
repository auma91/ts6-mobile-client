# Product design · approved baseline

The product owner selected the illustrated night palette and compact layout. Keep apricot actions, mint speaker cues and restrained landscape art as the default direction.

A person browsing a busy server should be able to tell where they are, who can hear them and exactly what they are sharing without opening a menu. Keep faces, names and messages prominent. Reserve strong color for the next action, voice activity and safety.

![Channel browser and join sheet, live room with a shared screen, and chat with the call minimized](docs/references/voice.svg)

![Audience and audio consent, a viewer with independent stream volume, and room details when sharing is unavailable](docs/references/sharing.svg)

![Local inbox, per-server identity and searchable settings](docs/references/identity.svg)

[Source reference index](docs/references/README.md) · [Feature availability](docs/product.md). These concepts assume a capable server and a verified media path. Never simulate a live capability. Names, artwork and colors are original samples, not a final brand.

## Shared native design

Design the task on iPhone first. Match the hierarchy, component shapes, density, labels, action positions and outcomes at equivalent widths on Android and iPad. Reuse native controls underneath custom styling. Respect safe areas, keyboard, system back gestures, accessibility settings, sharing, capture consent and system pickers. Return to the same draft and destination after a picker closes. Document material differences with the reason and comparable captures.

[Shared tokens](design.tokens.json) define theme roles, type, spacing, radii, sizes, targets and motion. Use logical points or dp for geometry, scalable system styles or sp for text, numeric font weights and milliseconds for duration. Rows can grow. Reserve decorative lines for separation and use a labeled shape with sufficient contrast for essential state. Keep elevation flat except for transient sheets. Artwork can use illustration colors independently of the controls.

Edit the JSON, run `python scripts/design_tokens.py --write`, then `python scripts/design_tokens.py`. Commit the generated Compose theme in the same change. Repository checks reject stale output, low-contrast text pairs and undersized targets. At Mac integration map the same roles to SwiftUI and UIKit and verify with matched captures. No Apple implementation on Windows.

For any additional screen, present its ID, revision, entry, main action and return path. Record explicit owner approval on the linked issue before implementation. A journey vote covers navigation. Keep proposals, raw feedback and private captures outside Git. Existing approved components can receive routine fixes without reopening their design.

## Navigation and composition

- Restore the last destination, including a channel conversation or private inbox, when still available. Fall back to recent conversations. First launch offers address or invite, nickname and an explained local identity default with an import option. Keep account setup optional. After a restart show disconnected state. Never silently reopen microphone or capture.
- At the root, a 64-unit rail holds Messages, grouped bookmarks, current connection marker, unread counts and Add. A server opens its last location. Preserve independent selection, search and scroll per server. In the initial milestone with one foreground server, switching while connected offers Cancel or Disconnect and switch, with sharing and transfer consequences. With multi-server parity, switching preserves existing connections. The user deliberately selects one transmit target. Keep chat, sharing and voice scoped to the intended server.
- Main pane has server name, search, collapsible actual hierarchy, server chat, channel names, lock/talk/occupancy hints and indented members. Preserve nested groups, order and meaningful spacers. Provide a breadcrumb and flatten excessive indentation after three levels. Distinguish selected from connected. A text-only group only appears when supported.
- Tap a channel to inspect. Show its path, visible people or an honest empty, hidden or loading state, passwords and denial reasons. A sheet offers **Join muted**, a mic preference and available chat. Treat server auto-placement as joined for listeners. Indicate actual location even before the user moves. Leaving a channel may require moving to a default channel or disconnecting. Name the real action.
- Chat pushes full width on phones. Show destination, members, search, chronological grouped messages, sender, time, unread divider, jump to latest and a keyboard-safe composer. Preserve scroll while reading. Long-press or the visible message menu opens Copy, local actions and supported server actions. Show pending, accepted, uncertain and failed sends. Never imply delivery or history the server cannot provide. Open attachments from the composer. Keep removable previews, progress and retry with the draft or message. Name the destination and any known quota before upload. Distinguish a channel file from a message attachment.
- Open server actions from its name and channel details from the chat header. Lead with visible members. Show files, media, links, pins or threads only with supported data and access. Keep direct invites separate from moderator actions. Use a native share sheet for valid invitations and never add credentials or invented expiration dates.
- Recover in place after a connection drop. Keep drafts, mark stale state, cancel transmission, offer Cancel retry and verify the destination again. Disconnect is a direct action. Explain consequences before interrupting an active share or transfer. Reopening the app never restores capture.
- Self opens a profile sheet. Banner, avatar, nickname, group and presence lead to Edit, Identities and Settings. Clearly separate server-visible changes from device-only choices. Settings search finds audio, voice mode, output, sharing, appearance, notifications, accessibility, storage, privacy and diagnostics. No store tabs. Activity, if enabled, shows only chosen local recents.
- At regular iPad width keep the rail, resizable tree (target 280–340 pt) and conversation or stage side by side. A trailing inspector shows members or files when space permits. Collapse the inspector first, then the tree. In Split View use phone navigation if the conversation would fall below 340 pt. Preserve selection, composer and one active call across resizing. Support keyboard focus, Escape to dismiss, search shortcut and pointer menus.

## Voice and sharing

1. **Enter.** Present the join sheet over the tree. Default muted. Mic denial leaves listening available. Show joining, full, locked, insufficient talk power, forced move and disconnected as distinct states. Confirm success from the server. Tapping an avatar never moves the user.
2. **Talk.** Room header holds collapse, channel, duration, output, invite when supported and chat. Fit an empty invitation, a single large avatar or an adaptive grid. Never reorder tiles as people speak. Add ring, waveform and spoken status on demand. Tap a member for volume, local mute, profile, poke and permitted moderation. Keep mute, deafen, Share screen and leave directly reachable. More exposes input mode, camera, reactions and invite when available. Surface camera beside Share on wider layouts. PTT replaces the secondary row with a large press target. Release, cancel, loss of focus and interruption close the gate.
3. **Watch.** A stream tile names its source and opens only on tap. Warn of peer address exposure before connecting when applicable. Support pin, fit, landscape, fullscreen, stream volume separate from voice, quality statistics and stop watching without leaving. Show a paused frame label on stall, then clear stale video. Never start another user's feed automatically.
4. **Present.** Share screen opens source, audience, quality (Auto first), optional supported device audio off by default and a privacy warning. Distinguish mic, app audio and camera. Confirm in the system picker. Cancel returns unchanged. Announce live only after media starts. Show a persistent source label, actual audience count only if known and one-tap **Stop sharing**. Revoke, leave, lock, connection loss or authority change stops capture and clears pending frames. Require new consent to resume. Unsupported paths explain why in room details. Never show a dead button or a fallback upload.
5. **Minimize.** Downward swipe from the header or collapse button returns to the prior page without hanging up. Keep a call bar with server/channel, elapsed time, mic control, expand and leave. While sharing keep Stop visible above keyboard and sheets. Add an in-app movable preview for an active stage, snap away from the composer and navigation, allow Hide and Move through accessible actions. Hide never stops capture. Suppress recursive previews during full display capture. System picture-in-picture needs separate platform validation.

### Call controls under load

Review the same active call full screen, minimized above a draft with the keyboard open, and during a route change. Keep the room name, mic state and sharing indicator legible together. Reserve stable positions for Mute and Stop sharing. Collapse secondary actions first at large type. Speaking, unread badges and incoming files must never shift a safety control under a finger. Preserve draft, scroll position and focus on return. Check the [combined journey](docs/verification.md#mobile-comparison) on phone and tablet.

## Visual and interaction rules

| Role | Dark reference | Use |
| --- | --- | --- |
| Rail / canvas / raised | `#0F1119` / `#151821` / `#222732` | Flat lists, fine separators, elevation for transient sheets |
| Primary / secondary text | `#F6F6FA` / `#AAB2C4` | Names and content / metadata |
| Apricot | `#FFB590` | Primary action with onAccent ink, selected row marker |
| Mint | `#75E6C2` | Confirmed voice and speaking plus a shape and label |
| Rose | `#FF9099` | Mic off and stop text on dark. White handset on `#BD3647` for leave |

Use platform text styles with system fonts. Start with 22–26 semibold titles, 16–17 body, 13–14 metadata, a 4-unit spacing grid, 16-unit margins, 44–48 compact interactive rows, 60–68 inbox rows, 12–16 control corners and 24–30 sheet corners. Large type grows rows and moves trailing actions below, keeping privacy controls visible. Use original geometric fallback portraits and optional landscape banners. No decorative blur behind text. Ship light, dark and system modes. Light starts with white surfaces, `#191D28` ink, `#535C70` secondary, `#933D19` action, `#06654C` live and `#A02237` danger. Check user accents and substitute a readable foreground.

- Respect edge back and predictive back. Drag only from a sheet handle or header, give lists scroll priority and settle by distance or velocity. Every gesture has a visible equivalent. Taps respond immediately. Use roughly 120 ms press feedback, 200 ms navigation and 260 ms sheet settle. Preserve finger position during interactive transitions. Reduced motion uses instant state changes or a short fade. Never delay mute for animation. Haptics are optional.
- Support VoiceOver, TalkBack, switch input, keyboard, RTL, bold text and 200% scaling. Use at least 44 pt / 48 dp targets, 4.5:1 normal text and 3:1 large text and essential graphics. Announce meaningful call changes once, suppress continuous meter chatter, trap focus within sheets and return it to the opener. No color-only cue. Avoid a press-and-hold requirement for speech.
- Compare empty, loading, very busy, private, denied, offline, reconnecting and partial-data screens in both themes. Review [device and task criteria](docs/verification.md) before release. The static boards illustrate composition. They do not exhaust the required controls or states.
