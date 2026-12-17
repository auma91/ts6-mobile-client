# Reference library

The owner supplied six initial images, three call screens and three messaging references. The twelve unmodified JPEGs live in `docs/references/originals/` in the original Windows checkout. Git ignores them because the screenshots expose identities, conversation previews and server names. Never use the originals as test data, shipped graphics or public PR evidence. Transfer privately with the owner's files at handoff, verify SHA-256 against the Windows copies and preserve the ignore rule. A clean clone contains the index, original concept boards and [redrawn architecture](../architecture.md).

| Local JPEG | Design information to preserve |
| --- | --- |
| 01-inbox.jpg | Persistent left server rail, recent conversations, snippets, recency, unread counts and anchored self |
| 02-profile.jpg | Banner, overlapping avatar, presence, identity switch and one prominent edit action |
| 03-settings.jpg | Searchable, grouped, dismissible settings with clear drill-down |
| 04-activity.jpg | Tabbed profile detail, short recent items. Avoid passive tracking |
| 05-native-boundary.jpg | Native UI and OS adapters above a shared contract |
| 06-infrastructure.jpg | Rust responsibilities and direct connection to existing servers |
| 07-join.jpg | Collapsible channel browser stays visible above an empty or populated join sheet |
| 08-voice.jpg | Expanded speaker stage, route, invite, chat, camera, mic, share, reactions and leave |
| 09-minimized.jpg | Live tile over navigation, inline member, mute state, call duration and persistent return path |
| 10-attachments.jpg | Inline image and document previews, individual removal, picker below the composer |
| 11-invite.jpg | Invite sheet with native sharing, copyable link and optional recipient search |
| 12-details.jpg | Tap the channel name for grouped members and accessible content tabs |

[Voice storyboard](voice.svg) · [Screen sharing storyboard](sharing.svg) · [Identity storyboard](identity.svg) · [Design decisions](../../DESIGN.md)

The boards are original static drawings with invented data. Still images establish layout and state changes. Timing, gesture physics and accessible alternatives are proposed in the design specification.
