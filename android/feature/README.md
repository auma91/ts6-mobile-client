# Android demo feature

`org.ts6mobile.feature.ClientApp()` opens the native Material 3 Compose preview. Northstar, its conversations and its media are deterministic synthetic data. The demo keeps state in memory and uses locally drawn illustrations. Locking the device or stopping the activity ends the simulated share, clears pending share consent and turns off the demo microphone. The call and drafts stay in memory. Starting another share requires fresh consent. Activity recreation also retains the conversation, selection and preferences. A fresh process starts a new demo.

## Try the preview

1. Open Messages and search for Mira. Open the private thread and add a sample message. Return to the inbox and use the Northstar rail button to browse the channel tree.
2. Preview Observatory and select **Join muted** to see a permission denial. Preview Campfire and select **Join muted** to enter sample voice. The member tiles stay in position and the speaking indicator names the sample speaker.
3. Try **Unmute** to see the microphone permission prompt. Enable demo microphone permission, return to the room and unmute explicitly. Deafen or change the output to close the mic.
4. In Campfire, try watching Mira’s illustrated stream and adjust its separate volume. Open **Share**, review the source and intended audience, and check that device audio starts off. Cancel once, then confirm a demo share. Open chat or minimize to another screen and select **Stop** from the call strip. The voice preview remains open.
5. Use the Northstar menu or room details to simulate a connection loss. Reconnect to browse again and join muted. Open your profile to edit the demo nickname or search Settings for Appearance.

The `SessionAdapter` port keeps the Compose presentation separate from the fixture implementation. `DemoSessionAdapter` applies demo intents to immutable snapshots. A production adapter must consume authoritative session snapshots and acknowledge intents asynchronously over the shared Rust boundary. The demo models permission and capture consent within the app and uses illustrations for media.

## Verification

Run `DemoSessionTest` in the feature JVM unit-test task and both `ClientFlowTest` and `ClientRecreationTest` in the connected Compose test task. See the [build and emulator instructions](../README.md). The fixture tests cover denied moves, explicit unmute, scoped chat, offline send rejection and stale consent. The Compose tests cover navigation, denied permission, connection recovery, search, chat, profile and persistent Stop.

Review day and night on a narrow phone and a tablet, including IME insets, 200% text, RTL, TalkBack, keyboard traversal and disabled system animations. Keep full accessibility, device and server validation open until reviewed evidence is available.
