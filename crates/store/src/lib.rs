//! Session contract for resolving scoped, opaque identity key handles.
//!
//! Supply the platform key port when handing a synchronized connection to the session.
//!
//! ```
//! use ts6_session::control::{Context, Control, Error};
//! use ts6_session::ports::{AudioSource, Clock, Transport};
//! use ts6_session::ChannelId;
//! use ts6_store::KeyPort;
//!
//! fn ready<T: Transport, A: AudioSource, C: Clock>(
//!     context: Context,
//!     channel: ChannelId,
//!     keys: &impl KeyPort,
//!     transport: T,
//!     audio: A,
//!     clock: C,
//! ) -> Result<Control<T, A, C>, Error> {
//!     Control::ready(context, channel, keys, transport, audio, clock)
//! }
//! ```

#![forbid(unsafe_code)]

pub use ts6_session::ports::KeyPort;
