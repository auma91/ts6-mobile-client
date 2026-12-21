//! Opt-in generated speech on the admitted local worker.

use super::{Attempt, End, hold_muted};
use crate::{
    admitted::chat::ChatControlError,
    connection::Mute,
    lab_policy::Placement,
    voice::{
        SpeechSessionError,
        duplex::{VoiceCaller, VoiceHold, VoiceOwner, VoiceOwnerError},
    },
};
use std::num::NonZeroU64;
use tokio::{sync::oneshot, time::Instant};

pub(super) struct SpeechCaller {
    voice: VoiceCaller,
    #[cfg(any(
        windows,
        all(
            feature = "paired-ffi",
            target_os = "android",
            target_arch = "x86_64",
            debug_assertions
        )
    ))]
    admission: super::AdmissionStage,
}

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
        use super::{AdmissionStage, LocalProfile, LocalRoute, Owner};
        use crate::voice::duplex::duplex;

        let route = LocalRoute::Loopback;
        let profile = LocalProfile::parse_framed(route, FRAME, input)?;
        let (caller, owner) = duplex(side, staged)?;
        let admission = AdmissionStage::default();
        let mut attempt = Self::spawn_owner(
            route,
            profile,
            Owner::Speech(Box::new(owner), Some(admission.clone())),
            None,
            None,
        )?;
        attempt.voice = Some(Box::new(SpeechCaller {
            voice: caller,
            admission,
        }));
        Some(attempt)
    }

    /// Last sanitized admission milestone. Read after joining the worker.
    #[cfg(windows)]
    pub fn speech_admission_code(&self) -> Option<&'static str> {
        self.voice.as_ref().map(|caller| caller.admission.code())
    }

    /// Private Rust control for the admitted speech attempt.
    pub fn voice_caller(&self) -> Option<&VoiceCaller> {
        self.voice.as_ref().map(|caller| &caller.voice)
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
        use super::{AdmissionStage, LocalProfile, LocalRoute, Owner};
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
        let admission = AdmissionStage::default();
        let mut attempt = Attempt::spawn_owner(
            route,
            profile,
            Owner::Speech(Box::new(owner), Some(admission.clone())),
            None,
            None,
        )?;
        attempt.voice = Some(Box::new(SpeechCaller {
            voice: caller,
            admission,
        }));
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

    /// Call only after `await_end` returns, before disposing of the attempt.
    /// Reports the recorded pump failure and PCM cancellation code, when present.
    pub fn voice_failure_code(&self) -> Option<String> {
        let caller = self.voice.as_ref()?;
        Some(format_voice_failure(
            caller.voice.pump_failure(),
            caller.voice.port().first_pcm_cancel_code(),
            &caller.admission,
        ))
    }
}

#[cfg(any(
    test,
    all(
        feature = "paired-ffi",
        target_os = "android",
        target_arch = "x86_64",
        debug_assertions
    )
))]
fn format_voice_failure(
    pump: Option<crate::voice::VoicePortError>,
    pcm: Option<u8>,
    admission: &super::AdmissionStage,
) -> String {
    use crate::voice::duplex::pump_code;

    match (pump.map(pump_code), pcm) {
        (Some(pump), Some(pcm)) => format!("pump={pump} pcm={pcm}"),
        (Some(pump), None) => format!("pump={pump}"),
        (None, Some(pcm)) => format!("pcm={pcm}"),
        (None, None) => format!("admission={}", admission.code()),
    }
}

pub(super) async fn run(
    placement: &Placement<'_>,
    handle: NonZeroU64,
    mute: &Mute,
    worker_bound: Instant,
    owner: VoiceOwner,
    stop: oneshot::Receiver<()>,
) -> End {
    await_owner(
        owner.run_for_hold(placement, handle, mute, worker_bound),
        async |hold| hold_muted(placement, stop, hold.wait()).await,
    )
    .await
}

async fn await_owner(
    owner: impl Future<Output = Result<VoiceHold, VoiceOwnerError>>,
    hold_muted: impl AsyncFnOnce(VoiceHold) -> End,
) -> End {
    // Stop revokes the voice gate. Await the owner's result through native
    // retirement and mute restoration so Stop cannot overwrite a failure.
    match owner.await {
        Ok(hold) => hold_muted(hold).await,
        Err(VoiceOwnerError::Speech(SpeechSessionError::Retire(_))) => End::UnverifiedRelease,
        Err(
            VoiceOwnerError::Binding(ChatControlError::Stopped | ChatControlError::Deadline)
            | VoiceOwnerError::Speech(SpeechSessionError::Deadline),
        ) => End::Stopped,
        Err(_) => End::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        local::{AdmissionStage, LocalProfile, LocalRoute, verify_shutdown},
        native,
    };
    use std::task::{Context, Poll, Waker};
    use tsclient_rs::ClientStatus;

    #[test]
    fn voice_failure_uses_admission_only_without_pump_or_pcm_evidence() {
        use crate::voice::VoicePortError;

        let admission = AdmissionStage::default();
        assert_eq!(
            format_voice_failure(None, None, &admission),
            "admission=pre_worker"
        );

        admission.placement_verified();
        for (pump, pcm, expected) in [
            (None, None, "admission=placement"),
            (None, Some(0), "pcm=0"),
            (Some(VoicePortError::Stopped), None, "pump=stopped"),
            (
                Some(VoicePortError::Speech(SpeechSessionError::Deadline)),
                Some(u8::MAX),
                "pump=deadline pcm=255",
            ),
        ] {
            assert_eq!(format_voice_failure(pump, pcm, &admission), expected);
        }
    }

    #[tokio::test]
    async fn late_stop_waits_for_the_owner_and_preserves_its_failure() {
        for (error, expected) in [
            (
                VoiceOwnerError::Binding(ChatControlError::Scope),
                End::Failed,
            ),
            (SpeechSessionError::Scope.into(), End::Failed),
            (SpeechSessionError::Pump.into(), End::Failed),
            (
                SpeechSessionError::Retire(native::Error::Teardown).into(),
                End::UnverifiedRelease,
            ),
        ] {
            let (stop, stopped) = oneshot::channel();
            let (restored, restoration) = oneshot::channel();
            let owner = async {
                let result = Err(error);
                restoration.await.unwrap();
                result
            };
            let mut end = std::pin::pin!(await_owner(owner, async |_| {
                stopped.await.unwrap();
                End::Stopped
            }));
            let cx = &mut Context::from_waker(Waker::noop());
            assert_eq!(end.as_mut().poll(cx), Poll::Pending);
            stop.send(()).unwrap();
            assert_eq!(end.as_mut().poll(cx), Poll::Pending);
            restored.send(()).unwrap();
            assert_eq!(end.as_mut().poll(cx), Poll::Ready(expected));
        }
    }

    #[tokio::test]
    async fn explicit_cancellation_and_deadline_require_verified_disconnect() {
        for error in [
            VoiceOwnerError::Binding(ChatControlError::Stopped),
            VoiceOwnerError::Binding(ChatControlError::Deadline),
            SpeechSessionError::Deadline.into(),
        ] {
            let end = await_owner(async { Err(error) }, async |_| {
                panic!("an interrupted owner cannot enter the verified hold")
            })
            .await;
            assert_eq!(end, End::Stopped);
            assert_eq!(
                verify_shutdown(end, async { Ok(()) }, || ClientStatus::Disconnected).await,
                End::Stopped,
            );
            assert_eq!(
                verify_shutdown(end, async { Ok(()) }, || ClientStatus::Connected).await,
                End::UnverifiedRelease,
            );
        }
    }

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
