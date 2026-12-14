# TeamSpeak Mobile Client

We’re building a replacement mobile app for TeamSpeak 6. Start with iOS and plan for Android support.

Use Conventional Commits (`type: subject` or `type(scope): subject`) and the `$conventional-commit-message` skill when available. Keep the full header to 72 characters or fewer. Start the subject with an imperative verb, skip the trailing period, and add a body only when it explains something the header cannot.

Use `$ts6-project-workflow` for planning and tracking project work. [BACKLOG.md](BACKLOG.md) links to the GitHub Project and issue tracker.

Use pstack for engineering. Before delegating, read [model routing](docs/pstack-routing.md). Use GPT‑6.3 Astra in a separate principal session for major decisions.

Give each writing agent its own worktree and branch. Review its diff, verify the issue’s acceptance criteria, and link the evidence in the PR. [Engineering setup](docs/engineering-setup.md) covers bootstrap, integration, and recovery.
