//! Opt-in generated speech on the admitted local worker.

use super::{Attempt, End, hold_muted};
use crate::{
    connection::Mute,
    lab_policy::Placement,
    voice::{
        SpeechSessionError,
        duplex::{VoiceCaller, VoiceOwner},
    },
};
use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::{sync::oneshot, time::Instant};

#[cfg(any(
    windows,
    all(
        feature = "paired-ffi",
        target_os = "android",
        target_arch = "x86_64",
        debug_assertions
    ),
    test
))]
const FRAME: &str = "paired-native-speech-v1\n";

impl Attempt {
    /// Private Windows harness entry. Wipe the caller's buffers after use.
    #[cfg(windows)]
    pub fn open_speech(input: &[u8], side: crate::text::PairSide, staged: &[u8]) -> Option<Self> {
        use super::{LocalProfile, LocalRoute, Owner};
        use crate::voice::duplex::duplex;

        let route = LocalRoute::Loopback;
        let profile = LocalProfile::parse_framed(route, FRAME, input)?;
        let (caller, owner) = duplex(side, staged)?;
        let mut attempt =
            Self::spawn_owner(route, profile, Owner::Speech(Box::new(owner)), None, None)?;
        attempt.voice = Some(Box::new(caller));
        Some(attempt)
    }

    /// Private Rust control for the admitted speech attempt.
    pub fn voice_caller(&self) -> Option<&VoiceCaller> {
        self.voice.as_deref()
    }
}

#[cfg(all(
    feature = "paired-ffi",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions
))]
use super::LocalInput;

#[cfg(all(
    feature = "paired-ffi",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions
))]
#[uniffi::export]
impl LocalInput {
    /// Consume the framed profile and the Rust copy of the staged speech.
    pub fn open_paired_speech(&self, staged: Vec<u8>) -> Option<std::sync::Arc<Attempt>> {
        use super::{LocalProfile, LocalRoute, Owner};
        use crate::{text::PairSide, voice::duplex::duplex};
        use zeroize::Zeroizing;

        let staged = Zeroizing::new(staged);
        let input = self.bytes.lock().ok()?.take()?;
        if input.len() != self.length {
            return None;
        }
        let route = LocalRoute::FFI;
        let profile = LocalProfile::parse_framed(route, FRAME, &input)?;
        drop(input);
        let (caller, owner) = duplex(PairSide::Android, &staged)?;
        drop(staged);
        let mut attempt =
            Attempt::spawn_owner(route, profile, Owner::Speech(Box::new(owner)), None, None)?;
        attempt.voice = Some(Box::new(caller));
        Some(std::sync::Arc::new(attempt))
    }
}

#[cfg(all(
    feature = "paired-ffi",
    target_os = "android",
    target_arch = "x86_64",
    debug_assertions
))]
#[uniffi::export]
impl Attempt {
    pub fn await_voice_proof(&self) -> Option<Vec<u8>> {
        Some(self.voice_caller()?.proof()?.to_vec())
    }

    pub fn bind_voice_proof(&self, proof: Vec<u8>) -> bool {
        let Some(voice) = self.voice_caller() else {
            return false;
        };
        proof.try_into().is_ok_and(|digest| voice.bind(digest))
    }

    pub fn await_voice_policy(&self) -> Option<Vec<u8>> {
        Some(self.voice_caller()?.policy()?.to_vec())
    }

    pub fn agree_voice_policy(&self, proof: Vec<u8>) -> bool {
        let Some(voice) = self.voice_caller() else {
            return false;
        };
        proof.try_into().is_ok_and(|digest| voice.agree(digest))
    }

    pub fn await_voice_ready(&self) -> bool {
        self.voice_caller().is_some_and(VoiceCaller::ready)
    }

    pub fn authorize_voice(&self) -> bool {
        self.voice_caller().is_some_and(VoiceCaller::authorize)
    }

    pub fn begin_talk(&self) -> bool {
        self.voice_caller()
            .is_some_and(|v| v.port().begin_talk().is_ok())
    }

    pub fn send_voice(&self, pcm: Vec<u8>) -> bool {
        let pcm = zeroize::Zeroizing::new(pcm);
        let Some(voice) = self.voice_caller() else {
            return false;
        };
        if pcm.len() != 2 * ts6_audio::FRAME_SAMPLES {
            voice.cancel();
            return false;
        }
        let mut frame = zeroize::Zeroizing::new([0; ts6_audio::FRAME_SAMPLES]);
        for (sample, pair) in frame.iter_mut().zip(pcm.as_chunks::<2>().0) {
            *sample = i16::from_le_bytes(*pair);
        }
        voice.port().send_voice(&frame[..]).is_ok()
    }

    pub fn take_voice(&self) -> Option<Vec<u8>> {
        let mut bytes = self.voice_caller()?.port().consume_voice(|frame| {
            let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(2 * frame.len()));
            for sample in frame {
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
            bytes
        })?;
        Some(std::mem::take(&mut *bytes))
    }

    pub fn end_talk(&self) {
        if let Some(voice) = self.voice_caller() {
            voice.port().end_talk();
        }
    }

    pub fn await_voice_release(&self) -> bool {
        self.voice_caller().is_some_and(VoiceCaller::released)
    }

    pub fn restore_voice_mute(&self) -> bool {
        self.voice_caller().is_some_and(VoiceCaller::restore_mute)
    }

    pub fn await_voice_report(&self) -> Option<Vec<i32>> {
        let (sent, report) = self.voice_caller()?.report()?;
        Some(vec![
            sent.try_into().ok()?,
            report.expected.try_into().ok()?,
            report.matched.try_into().ok()?,
        ])
    }
}

pub(super) async fn run(
    placement: &Placement<'_>,
    handle: NonZeroU64,
    mute: &Mute,
    deadline: Instant,
    owner: VoiceOwner,
    stop: oneshot::Receiver<()>,
    stopping: &AtomicBool,
) -> End {
    // The stop path cancels the caller's gate. Keep polling the owner through
    // native retirement and mute restoration before releasing the SDK client.
    match owner.run(placement, handle, mute, deadline).await {
        Ok(()) => hold_muted(placement, stop, tokio::time::sleep_until(deadline)).await,
        Err(SpeechSessionError::Retire(_)) => End::UnverifiedRelease,
        Err(SpeechSessionError::Deadline) => End::Stopped,
        Err(_) if stopping.load(Ordering::Acquire) => End::Stopped,
        Err(_) => End::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::FRAME;
    use crate::local::{LocalProfile, LocalRoute};

    #[test]
    fn speech_frame_requires_its_mode_and_route() {
        let route = LocalRoute::Loopback;
        let fields = "synthetic\n1\n9987\nfixture";
        let speech = format!("{}{FRAME}{fields}", route.header());
        let chat = format!("{}paired-native-chat-v1\n{fields}", route.header());
        assert!(LocalProfile::parse_framed(route, FRAME, speech.as_bytes()).is_some());
        assert!(LocalProfile::parse_framed(route, FRAME, chat.as_bytes()).is_none());
        assert!(LocalProfile::parse(speech.as_bytes()).is_none());
        assert!(
            LocalProfile::parse_framed(LocalRoute::EmulatorHost, FRAME, speech.as_bytes())
                .is_none()
        );
    }
}
