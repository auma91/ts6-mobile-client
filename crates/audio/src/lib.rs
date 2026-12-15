//! Session contracts for device audio capture and registration tokens.
//!
//! Check the frame's original capture token immediately before transmission.
//!
//! ```
//! use ts6_audio::{AudioCapture, AudioSource};
//! use ts6_session::control::Control;
//! use ts6_session::ports::{Clock, Transport};
//!
//! fn may_transmit(
//!     session: &Control<impl Transport, impl AudioSource, impl Clock>,
//!     registration: AudioCapture,
//! ) -> bool {
//!     session.can_transmit_audio(registration)
//! }
//! ```

#![forbid(unsafe_code)]

pub use ts6_session::control::AudioCapture;
pub use ts6_session::ports::AudioSource;
