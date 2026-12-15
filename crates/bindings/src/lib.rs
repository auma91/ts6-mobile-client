//! Versioned session types for the native control boundary.
//!
//! Recover receipt identities at the current snapshot before handling outcomes.
//!
//! ```
//! use ts6_bindings::{Cursor, ReceiptId, Snapshot, SCHEMA};
//! use ts6_session::control::{Control, Error};
//! use ts6_session::ports::{AudioSource, Clock, Transport};
//!
//! fn pending_receipts(
//!     session: &Control<impl Transport, impl AudioSource, impl Clock>,
//! ) -> Result<Vec<ReceiptId>, Error> {
//!     let snapshot: Snapshot = session.snapshot();
//!     if snapshot.schema != SCHEMA {
//!         return Err(Error::Schema);
//!     }
//!     let cursor: Cursor = snapshot.cursor();
//!     let receipts = session.terminal_receipts(cursor)?;
//!     Ok(receipts.iter().map(|receipt| receipt.identity()).collect())
//! }
//! ```

#![forbid(unsafe_code)]

pub use ts6_session::control::{Cursor, ReceiptId, Snapshot, SCHEMA};
