# TeamSpeak Mobile Client

A free, open-source native client for TeamSpeak 3 and 6 in early development. iPhone and iPad guide the experience. The Windows phase validates the shared Rust engine on Android first. The [Android preview](android/README.md) uses sample data. Separate Android emulator builds have tested muted login, chat and generated speech on a local TS6 server. See the [scope of the tests](docs/product.md#android-lab-evidence). Development continues on `codex/windows-integration`.

The approved goal is [feature coverage on existing servers](docs/compatibility.md). Original project code uses [Apache-2.0](LICENSE). Third-party components retain their own licenses.

Start with the [product and feature matrix](docs/product.md), [screen concepts](DESIGN.md), [architecture and decisions](docs/architecture.md), [protocol and license evidence](docs/research.md), [threat model](docs/threat-model.md) and [release checks](docs/verification.md).

See the [project backlog](BACKLOG.md) for milestones and tasks.

See [engineering setup](docs/engineering-setup.md) for Codex, PStack, and the development workflow.

Run `python scripts/check_contract.py` with stable Rust and Python 3.11+ to verify the [offline session scenarios](fixtures/README.md), fixture hashes and snapshot traces.
