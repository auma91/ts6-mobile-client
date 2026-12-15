//! Portable 48 kHz mono PCM processing with 20 ms frames.
//!
//! The session owner runs control and transmission. Packet processing and
//! mixing stay off the device callback thread. Create and drop ring endpoints
//! outside callbacks. After an authorized press, claim its endpoints with
//! [`CaptureRegistrations::take`] for PTT or explicitly opt into
//! [`CaptureRegistrations::take_voice_activation`] for one registration.
//! Give the input endpoint to the device.
//! Pass the same session to [`CaptureSender::transmit_next`] at the send boundary.
//!
//! Deafen closes mic capture through the session. The host also stops its
//! playback writer and discards mixed and queued receive audio on deafen.
//! A route change starts by interrupting the session. After closing the
//! affected endpoints, the host stops the device and waits for outstanding
//! callbacks before releasing them. Old endpoints stay closed, and the next
//! capture registration requires a fresh PTT press.
//!
//! ```
//! use ts6_audio::{CaptureSender, CaptureSource, PcmFrame};
//! use ts6_session::{control::Control, ports::{Clock, Transport}};
//!
//! fn send_next(
//!     session: &Control<impl Transport, CaptureSource, impl Clock>,
//!     sender: &mut CaptureSender,
//!     now_ms: u64,
//!     send: impl FnOnce(&PcmFrame, u64),
//! ) {
//!     sender.transmit_next(session, now_ms, send);
//! }
//! ```

#![forbid(unsafe_code)]

mod activation;
mod capture;
mod jitter;
mod mixer;
mod playback;
mod ring;
pub mod wire;

pub use activation::VoiceActivation;
pub use capture::{
    capture_source, CaptureCallback, CaptureGuard, CaptureRegistrations, CaptureSender, CaptureSource,
    CaptureStats, MAX_CAPTURE_AGE_MS,
};
pub use jitter::{JitterStats, PacketAdmission, JITTER_DELAY_MS, JITTER_FRAMES};
pub use mixer::{Mixer, SpeakerGain, MAX_SPEAKERS};
pub use playback::{playback, PlaybackCallback, PlaybackStats, PlaybackWriter};
pub use ts6_session::control::AudioCapture;
pub use ts6_session::ports::AudioSource;

pub const SAMPLE_RATE_HZ: usize = 48_000;
pub const FRAME_MS: u64 = 20;
pub const FRAME_SAMPLES: usize = SAMPLE_RATE_HZ / 1_000 * FRAME_MS as usize;
pub const RING_FRAMES: usize = 4;

pub type PcmFrame = [i16; FRAME_SAMPLES];
