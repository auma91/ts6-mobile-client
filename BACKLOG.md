# TS6 Mobile Client backlog

The first milestone is two-way voice on an iPhone against a real TeamSpeak 6 server. Use this backlog until the GitHub Project is linked.

| ID | Type | Work item | Status | Blocked by | Acceptance criteria |
| --- | --- | --- | --- | --- | --- |
| TS6-1 | Epic | Prove two-way voice on iOS | Backlog | | An iPhone joins the same channel as the official client and sends and receives intelligible voice. |
| TS6-2 | Spike | Verify the Rust transport against TeamSpeak 6 | Ready | | Record the test server version, a successful connection and channel listing, and any gaps that affect voice. |
| TS6-3 | Task | Verify a macOS build and test path | Ready | | An Xcode build and a simulator smoke test run on a Mac or a macOS CI runner. |
| TS6-4 | Story | Browse and join channels from SwiftUI | Ready | | With a simulated connection, a user can browse channels, join one, and see connection failures. |
| TS6-5 | Task | Connect Swift to the Rust session API | Backlog | TS6-2, TS6-3 | A Swift test calls the generated bindings and receives connection and channel updates. |
| TS6-6 | Story | Send and receive voice on a real iPhone | Backlog | TS6-4, TS6-5 | On an iPhone, join a channel and confirm audible voice in both directions with the official client. |
| TS6-7 | Epic | Prove Android can use the shared client core | Backlog | TS6-1 | A Kotlin prototype builds and exercises the shared connection and channel interface. |

TS6-2 through TS6-6 belong to TS6-1. The transport check, macOS verification, and SwiftUI work can start in parallel. One coordinator owns changes to the shared Swift–Rust interface.

## Workflow

| Status | When to use it |
| --- | --- |
| Backlog | Work is proposed, depends on unfinished work, or needs more definition. |
| Ready | The outcome and how to verify it are clear. The dependencies are satisfied. |
| In Progress | A person or agent is working on the issue. |
| In Review | A PR or verification result is ready for review. |
| Blocked | Started work cannot continue. Record what needs to happen next. |
| Done | Acceptance criteria are verified and any required PR is merged. |

## GitHub Projects setup

1. On the GitHub account or organization that owns the repo, create a private project named **TS6 Mobile Client** with a Board view. Link the repository to the project. Group cards by **Status** and add the statuses above.
2. Add a Table view with **Parent issue** and **Sub-issue progress**. Create the epics as parent issues and add stories and tasks as sub-issues. Use GitHub's **Blocked by** relationships for dependencies.
3. Enable the built-in auto-add workflow for new open issues from this repo. Set newly added items to **Backlog**. Add the existing issues or import the starter items above once. Use GitHub for status updates after the board is linked and keep a link to it here.

[Create a GitHub Project](https://docs.github.com/en/issues/planning-and-tracking-with-projects/creating-projects/creating-a-project) · [Parent issue and progress fields](https://docs.github.com/en/issues/planning-and-tracking-with-projects/understanding-fields/about-parent-issue-and-sub-issue-progress-fields) · [Built-in workflows](https://docs.github.com/en/issues/planning-and-tracking-with-projects/automating-your-project/using-the-built-in-automations)
