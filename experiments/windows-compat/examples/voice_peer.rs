//! One isolated Windows endpoint. The host exchanges paired evidence via
//! private pipes, checks both participants and owns a hard lifetime bound.
#[cfg(all(windows, feature = "lab-speech"))]
mod lab {
    use std::{
        fmt,
        io::{self, Read, Write},
        panic::{AssertUnwindSafe, catch_unwind},
        sync::mpsc,
        thread,
        time::Duration,
    };
    use ts6_codec_probe::{generated::parse_sources, track::has_paired_reference_codec};
    use windows_compat::{
        local::{Attempt, End},
        text::PairSide,
        voice::{
            VOICE_INCOMING_CAPACITY, VoicePortError,
            duplex::{VoiceCaller, pump_code},
        },
    };
    use zeroize::Zeroizing;

    type Result<T, E = &'static str> = std::result::Result<T, E>;
    const PRE_WORKER: &str = "pre_worker";
    const RECEIVE_POLL: Duration = Duration::from_millis(4);

    pub(super) struct PeerError {
        code: &'static str,
        admission: &'static str,
        first: Option<&'static str>,
        pump: Option<VoicePortError>,
        acknowledged: Option<usize>,
        pcm: Option<u8>,
    }

    impl PeerError {
        fn at(code: &'static str, admission: &'static str) -> Self {
            Self {
                code,
                admission,
                first: None,
                pump: None,
                acknowledged: None,
                pcm: None,
            }
        }

        fn with_voice_evidence(
            mut self,
            pump: Option<VoicePortError>,
            acknowledged: Option<usize>,
            pcm: Option<u8>,
        ) -> Self {
            self.pump = pump;
            self.acknowledged = acknowledged;
            self.pcm = pcm;
            self
        }
    }

    impl From<&'static str> for PeerError {
        fn from(code: &'static str) -> Self {
            Self::at(code, PRE_WORKER)
        }
    }

    impl fmt::Display for PeerError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                f,
                "voice_peer code={} admission={}",
                self.code, self.admission
            )?;
            if let Some(first) = self.first {
                write!(f, " first={first}")?;
            }
            if let Some(pump) = self.pump {
                write!(f, " pump={}", pump_code(pump))?;
            }
            if let Some(acknowledged) = self.acknowledged {
                write!(f, " sent={acknowledged}")?;
            }
            if let Some(pcm) = self.pcm {
                write!(f, " pcm={pcm}")?;
            }
            Ok(())
        }
    }

    fn check_codec(matches_reference: bool) -> Result<(), PeerError> {
        matches_reference.then_some(()).ok_or("codec_flavor".into())
    }

    fn check_completion(
        result: Result<()>,
        end: End,
        admission: &'static str,
    ) -> Result<(), PeerError> {
        let code = match end {
            End::Stopped => return result.map_err(|code| PeerError::at(code, admission)),
            End::Failed => "failed",
            End::UnverifiedRelease => "unverified_release",
        };
        Err(PeerError {
            first: result.err(),
            ..PeerError::at(code, admission)
        })
    }

    fn read<const N: usize>() -> Result<[u8; N]> {
        let mut buf = [0; N];
        io::stdin().read_exact(&mut buf).map_err(|_| "input")?;
        Ok(buf)
    }
    fn reply(bytes: &[u8]) -> Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(bytes)
            .and_then(|()| out.flush())
            .map_err(|_| "output")
    }

    fn with_receive_drain(
        mut consume: impl FnMut() -> Option<bool> + Send,
        send_and_release: impl FnOnce() -> Result<()>,
    ) -> Result<(usize, usize)> {
        thread::scope(|scope| {
            // Dropping the sender also wakes the worker during unwinding.
            let (stop, stopped) = mpsc::sync_channel::<()>(0);
            let drain = thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let mut heard = 0;
                    let mut active = 0;
                    loop {
                        for _ in 0..VOICE_INCOMING_CAPACITY {
                            let Some(is_active) = consume() else {
                                break;
                            };
                            heard += 1;
                            if is_active {
                                active += 1;
                            }
                        }
                        // A busy receive turn can look like an empty queue.
                        // Retry independently of sends, with a wait after each batch.
                        match stopped.recv_timeout(RECEIVE_POLL) {
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            _ => return (heard, active),
                        }
                    }
                })
                .map_err(|_| "drain")?;
            let result = send_and_release();
            drop(stop);
            let counts = drain.join().map_err(|_| "drain");
            result.and(counts)
        })
    }

    fn exchange(
        voice: &VoiceCaller,
        side: PairSide,
        staged: &[u8],
        acknowledged: &mut Option<usize>,
    ) -> Result<()> {
        let [a, b] = parse_sources(staged).ok_or("fixture")?;
        let (frames, expected) = match side {
            PairSide::Android => (a, b.len()),
            PairSide::Windows => (b, a.len()),
        };
        reply(&voice.proof().ok_or("proof")?)?;
        if !voice.bind(read()?) {
            return Err("peer");
        }
        reply(&voice.policy().ok_or("policy")?)?;
        if !voice.agree(read()?) || !voice.ready() {
            return Err("ready");
        }
        reply(b"R")?;
        if read::<1>()? != *b"G" || !voice.authorize() {
            return Err("go");
        }
        let port = voice.port();
        port.begin_talk().map_err(|_| "press")?;
        let sent = acknowledged.insert(0);
        let (heard, active) = with_receive_drain(
            || port.consume_voice(|pcm| pcm.iter().any(|sample| sample.unsigned_abs() > 100)),
            || {
                for pcm in &frames {
                    // The port paces and acknowledges every frame before accepting more.
                    port.send_voice(pcm).map_err(|_| "frame")?;
                    *sent += 1;
                }
                port.end_talk();
                // The owner still delivers the tail while release proof is pending.
                catch_unwind(AssertUnwindSafe(|| voice.released()))
                    .unwrap_or(false)
                    .then_some(())
                    .ok_or("release")
            },
        )?;
        reply(b"L")?;
        if read::<1>()? != *b"M" || !voice.restore_mute() {
            return Err("restore");
        }
        let (sent, report) = voice.report().ok_or("report")?;
        if sent != frames.len()
            || expected != report.expected
            || report.matched * 100 < expected * 95
            || heard != report.matched
            || active < 3
        {
            return Err("coverage");
        }
        reply(b"V")?;
        for count in [sent, expected, report.matched, heard] {
            reply(&u16::try_from(count).map_err(|_| "count")?.to_le_bytes())?;
        }
        if read::<1>()? != *b"F" {
            return Err("finish");
        }
        Ok(())
    }

    pub(super) fn run() -> Result<(), PeerError> {
        // The parent is responsible for the privacy of both pipes.
        if !winapi_util::file::typ(io::stdin()).is_ok_and(|kind| kind.is_pipe())
            || !winapi_util::file::typ(io::stdout()).is_ok_and(|kind| kind.is_pipe())
        {
            return Err("pipe".into());
        }
        let side = match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
            [s] if s == "--first-fixture" => PairSide::Android,
            [s] if s == "--second-fixture" => PairSide::Windows,
            _ => return Err("side".into()),
        };
        let size = usize::from(u16::from_le_bytes(read()?));
        if !(1..=1280).contains(&size) {
            return Err("size".into());
        }
        let mut input = Zeroizing::new(vec![0; size]);
        io::stdin().read_exact(&mut input).map_err(|_| "profile")?;
        let count = u32::from_le_bytes(read()?) as usize;
        if !(96008..=1920008).contains(&count) {
            return Err("length".into());
        }
        let mut staged = Zeroizing::new(vec![0; count]);
        io::stdin().read_exact(&mut staged).map_err(|_| "speech")?;
        check_codec(has_paired_reference_codec())?;
        let owner = Attempt::open_speech(&input, side, &staged).ok_or("open")?;
        drop(input);
        let voice = owner.voice_caller();
        let mut acknowledged = None;
        let result = voice
            .ok_or("missing_owner")
            .and_then(|voice| exchange(voice, side, &staged, &mut acknowledged));
        owner.request_stop();
        let end = owner.await_end();
        let admission = owner.speech_admission_code().unwrap_or(PRE_WORKER);
        check_completion(result, end, admission)
            .and_then(|()| reply(b"X").map_err(|code| PeerError::at(code, admission)))
            .map_err(|error| {
                error.with_voice_evidence(
                    voice.and_then(VoiceCaller::pump_failure),
                    acknowledged,
                    voice.and_then(|voice| voice.port().first_pcm_cancel_code()),
                )
            })
    }

    #[cfg(test)]
    #[test]
    fn consumes_during_pending_send_and_release() {
        let (frames, pending) = mpsc::sync_channel(1);
        let (consumed, observed) = mpsc::sync_channel(1);
        let watchdog = Duration::from_secs(5);
        let counts = with_receive_drain(
            move || {
                let frame = pending.try_recv().ok()?;
                consumed.try_send(frame).unwrap();
                frame
            },
            || {
                // Simulate a busy receive turn while the send is still in flight.
                frames.try_send(None).unwrap();
                assert_eq!(observed.recv_timeout(watchdog), Ok(None));
                // The send cannot complete until a later poll consumes the frame.
                frames.try_send(Some(true)).unwrap();
                assert_eq!(observed.recv_timeout(watchdog), Ok(Some(true)));
                // Release proof also waits for consumption of its tail.
                frames.try_send(Some(false)).unwrap();
                assert_eq!(observed.recv_timeout(watchdog), Ok(Some(false)));
                Ok(())
            },
        );
        assert_eq!(counts, Ok((2, 1)));
    }

    #[cfg(test)]
    #[test]
    fn joins_consumer_on_send_or_release_failure() {
        for error in ["frame", "release"] {
            let (worker_lifetime, joined) = mpsc::channel::<()>();
            let result = with_receive_drain(
                move || {
                    let _keep_alive = &worker_lifetime;
                    None
                },
                || Err(error),
            );
            assert_eq!(result, Err(error));
            assert_eq!(joined.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
    }

    #[cfg(test)]
    #[test]
    fn codec_flavor_failure_is_static_and_pre_worker() {
        assert!(check_codec(true).is_ok());
        assert_eq!(
            check_codec(false).unwrap_err().to_string(),
            "voice_peer code=codec_flavor admission=pre_worker"
        );
    }

    #[cfg(test)]
    #[test]
    fn failure_reports_admission_and_preserves_release_precedence() {
        assert_eq!(
            PeerError::from("open").to_string(),
            "voice_peer code=open admission=pre_worker"
        );
        assert!(check_completion(Ok(()), End::Stopped, "mute_seen").is_ok());
        let failed = check_completion(Err("proof"), End::Stopped, "welcome").unwrap_err();
        assert_eq!(
            failed.to_string(),
            "voice_peer code=proof admission=welcome"
        );

        for (end, code) in [
            (End::Failed, "failed"),
            (End::UnverifiedRelease, "unverified_release"),
        ] {
            let failed = check_completion(Ok(()), end, "mute_seen").unwrap_err();
            assert_eq!(
                failed.to_string(),
                format!("voice_peer code={code} admission=mute_seen")
            );
            let failed = check_completion(Err("proof"), end, "mute_update").unwrap_err();
            assert_eq!(
                failed.to_string(),
                format!("voice_peer code={code} admission=mute_update first=proof")
            );
        }
    }

    #[cfg(test)]
    #[test]
    fn frame_failure_reports_pump_cause_and_acknowledged_sends() {
        use windows_compat::voice::{ObservationError, SpeechSendError, SpeechSessionError};

        let failed = check_completion(Err("frame"), End::Failed, "mute_seen")
            .unwrap_err()
            .with_voice_evidence(
                Some(VoicePortError::Speech(SpeechSessionError::Send(
                    SpeechSendError::Capture,
                ))),
                Some(0),
                None,
            );
        assert_eq!(
            failed.to_string(),
            "voice_peer code=failed admission=mute_seen first=frame pump=capture sent=0"
        );

        let failed = check_completion(Err("frame"), End::UnverifiedRelease, "mute_seen")
            .unwrap_err()
            .with_voice_evidence(
                Some(VoicePortError::Speech(SpeechSessionError::Receive(
                    ObservationError::Dropped,
                ))),
                Some(17),
                None,
            );
        assert_eq!(
            failed.to_string(),
            "voice_peer code=unverified_release admission=mute_seen first=frame pump=receive_dropped sent=17"
        );
    }

    #[cfg(test)]
    #[test]
    fn pcm_cancellation_appends_to_the_error_line() {
        let failed = check_completion(Err("frame"), End::UnverifiedRelease, "mute_seen")
            .unwrap_err()
            .with_voice_evidence(Some(VoicePortError::Stopped), Some(25), Some(255));
        assert_eq!(
            failed.to_string(),
            "voice_peer code=unverified_release admission=mute_seen first=frame pump=stopped sent=25 pcm=255"
        );
    }
}

#[cfg(all(windows, feature = "lab-speech"))]
fn main() -> std::process::ExitCode {
    use std::io::Write as _;

    match lab::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(windows, feature = "lab-speech")))]
fn main() {
    std::process::exit(1)
}
