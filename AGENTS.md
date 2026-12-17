# TeamSpeak Mobile Client

Build a free, open-source native TeamSpeak 3/6 client. iPhone and iPad lead product design. Prove the shared Rust core on Windows and Android first. Defer all Apple implementation and validation to the Mac.

Read [product scope](docs/product.md), [design](DESIGN.md), [architecture](docs/architecture.md) and [release gates](docs/verification.md). The owner approved the full client baseline. Start with contracts, synthetic fixtures and mocks. Deliver all feasible [desktop and Discord-style workflows](docs/compatibility.md) on existing servers. Prove each TS6 feature separately. No new backend, ads, paywalls, mandatory relay, WebViews or shared UI runtime.

Keep [research](docs/research.md) separate. Never publish private references, captures, identities, credentials or proprietary code. Check provenance and redistribution rights before adopting dependencies or generated data.

Keep comparison-only desktop research private. Never include the designated benchmark client's name, aliases, links or identifiers in files, branches, commit messages, issues or PRs. Cite the protocol or library directly. Preserve required notices and exclude any material that cannot meet both rules.

Use `$ts6-mobile-design` for native UI. Share [tokens](design.tokens.json) and interaction patterns across platforms. Preserve native system behavior. Confirm each new screen revision with the owner before implementing it. Journey approval covers the flow only. Include sanitized visual evidence for visible changes. See [design workflow](DESIGN.md#shared-native-design).

Use Conventional Commits (`type: subject` or `type(scope): subject`) and the `$conventional-commit-message` skill when available. Keep the full header to 72 characters or fewer. Start the subject with an imperative verb, skip the trailing period, and add a body only when it explains something the header cannot.

Use `$ts6-project-workflow` for planning and tracking project work. [BACKLOG.md](BACKLOG.md) links to the GitHub Project and issue tracker.

Ship [one testable outcome](docs/delivery.md#size-and-sequence) at a time. Try the shortest safe path first. Reuse authorization within its scope. Justify each new prerequisite with a requirement, observed failure or specific risk.

Use PStack selectively. Follow [model routing](docs/pstack-routing.md) for every delegation. Use a separate GPT-6.3 Astra principal for planning and major decisions. Use pinned Sol for subagents, research, reviews and routine coding. Session 3 may assign up to two direct Astra High writers for exceptional coding tasks within the eight-worker total. Only verified Sol can substitute. Stop dispatch if verification fails.

Two Astra High coordinators share the [Windows worker pool](docs/pstack-routing.md#windows-worker-pool). Session 3 owns Rust, public interfaces, review scheduling and protected integration. The Android coordinator assigns Kotlin, Compose and device work within its reservation. Prioritize a muted connection, live channels and members, clean reconnect, then two-way text and voice. The existing preview is a checkpoint. Full visual polish remains a release requirement.

Give each writer an isolated branch and worktree. Session 3 integrates reviewed commits on `codex/windows-integration` using Git. Run one independent Sol High review per change alongside CI. Keep development moving during review. One coordinator merges eligible PRs into protected `master` after independent review and checks. Link evidence in the issue. See [engineering setup](docs/engineering-setup.md). Follow [verified delivery](docs/delivery.md) for automatic routine merges. Keep releases and consequential decisions with the owner. Use `$ts6-progress` for product updates.
