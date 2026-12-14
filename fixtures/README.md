# Offline session contract v1

Run `cargo test --workspace --locked` from the repository root. The Rust test queues synthetic inputs through a mock transport and compares every public field after each step. Replay the same UTF-8 TSV vectors from Kotlin and later Swift. No password, live host, credentials or third-party code required.

Each row in [session-v1.tsv](session-v1.tsv) starts with the event epoch, action and two integer arguments. Remaining columns are the expected snapshot. The first line names columns. Zero denotes absent identifiers or false flags. A numeric share state is a pending consent request. Only `live` represents a confirmed broadcast. Revisions advance once per observable state change.

- `ready` and `forced` take the confirmed channel in A. Only Ready with a newer epoch can establish a session.
- `move` takes a request ID and destination. `result` returns its ID and success flag. `capability` takes a sharing availability flag.
- `choose` takes a fresh ID. `broadcast` reports its ID and successful negotiation flag. Moves and share requests share an increasing ID sequence per epoch.
- `open` is a permission-checked local intent. `mute` closes only the mic. `stop` ends or cancels sharing. `interrupt` closes both gates. `lost` ends the session.

This initial contract models state transitions. It cannot acquire a microphone, capture a screen, negotiate a stream or contact a server. Native I/O, queue disposal, network interoperability and the rest of the application contracts need their own tests.
