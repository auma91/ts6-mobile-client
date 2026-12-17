---
name: ts6-mobile-design
description: Design, implement or review the native TeamSpeak mobile UI, cross-platform tokens, motion and screen parity. Use for visible client work and design reviews. Skip transport-only changes.
---

# Mobile design

Read [DESIGN.md](../../../DESIGN.md) and the relevant [mobile comparison](../../../docs/verification.md#mobile-comparison). Use the approved revision on the linked issue. Start with the person's goal and the current server, conversation, audio and sharing state. Keep personal references and review exports outside Git.

## Make one interaction work

- Trace entry, success, interruption and return. Keep the confirmed room, selected conversation, microphone and sharing audience distinct. Match the real capability and preserve drafts for their original destination.
- Use the same component hierarchy, action names, relative placement and outcomes on both platforms. Follow the native back, picker, permission and accessibility conventions. Preserve a visible alternative to gestures. Fit the keyboard before shrinking content. Keep Mute and Stop within reach.
- Reuse [tokens](../../../design.tokens.json) and existing components. Preview the densest state alongside a quiet one. For a new screen show its entry and exit in the journey, give it a stable ID and request explicit approval before implementation. Record the decision on the issue. A flow approval alone covers navigation only.
- A review should identify the visible problem, its effect and the smallest correction. Reproduce at phone and tablet widths, light and dark, large type, RTL and reduced motion where relevant. Exercise focus return, screen reader labels and changing voice state. Compare actual captures at equal content size. Separate preview, emulator, live and hardware evidence.

## Select guidance by task

On Windows, use the approved Kotlin and Compose references below only for the question at hand. The host project owns builds, agents, tests and integration. Keep the checked-in Gradle wrapper and dependency verification. Never replace the project workflow with a third-party runner.

- Component API or motion — `compose-component-design`, `compose-animations`.
- Ownership or lifecycle — `compose-state-and-effects`, `kotlin-concurrency-and-flow`.
- Measured jank, keyboard or a regression — `compose-performance`, `compose-focus-navigation`, `compose-ui-testing-patterns`.
- Kotlin boundaries or branching — `kotlin-api-design`, `kotlin-control-flow`.

Read the chosen `<name>/SKILL.md` under `.tools/mobile-skills/293ea797b14411012e1c80078f8322a77e612e28/` in the primary checkout (first entry in `git worktree list --porcelain`). For a clean setup, install just those nine directories from [the pinned source](https://github.com/chrisbanes/skills/tree/293ea797b14411012e1c80078f8322a77e612e28/skills) with the skill installer using that revision and destination. Ignore upstream references to optional build wrappers. Guidance is supplemental and a missing local pack never blocks work.

On Mac only, verify the installed `swiftui-pro` against the project's deployment target. Use UIKit when appropriate. Apply GStack iOS QA and design review as specified in the release checks. Leave native Apple checks pending on Windows.
