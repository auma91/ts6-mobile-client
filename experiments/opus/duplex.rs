//! Two Rust owners, connected loopback sockets and synthetic device samples.
//! Only locally generated, byte-matched datagrams reach the reference decoder.
use super::*;
use std::{
    net::{Ipv4Addr, UdpSocket},
    num::NonZeroU64,
};
use ts6_audio::{
    capture_source, CaptureCallback, CaptureSender, CaptureSource, Mixer, PacketAdmission,
    PlaybackCallback, PlaybackWriter, SpeakerGain, JITTER_DELAY_MS,
};
use ts6_bindings::Session;
use ts6_session::{
    control::{
        Capability, Command, Context, Control, Evidence, Intent, Permissions, Update, SCHEMA,
    },
    ports::mock::{FakeClock, MockKey, MockTransport},
};

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

struct Endpoint {
    session: Session<MockTransport, CaptureSource, FakeClock>,
    socket: UdpSocket,
    input: CaptureCallback,
    sender: CaptureSender,
    encoder: Encoder,
    decoder: Decoder,
    mixer: Mixer,
    writer: PlaybackWriter,
    output: PlaybackCallback,
    tone: PcmFrame,
    hz: f64,
}

impl Endpoint {
    fn new(identity: u64, hz: f64) -> Self {
        let candidate = Context::new(id(1), id(identity), id(1));
        let keys = MockKey {
            server: candidate.server,
            identity: candidate.identity,
            locked: false,
        };
        let (source, mut registrations) = capture_source();
        let session = Session::open(
            Control::ready(
                candidate,
                id(9),
                &keys,
                MockTransport::default(),
                source,
                FakeClock::default(),
            )
            .unwrap(),
        );
        let context = session.snapshot().context;
        session
            .update(
                context,
                1,
                Update::Permissions(
                    id(9),
                    Permissions {
                        talk: Capability::Available(Evidence::Synthetic),
                        ..Permissions::default()
                    },
                ),
            )
            .unwrap();
        session
            .update(context, 2, Update::MicPermission(true))
            .unwrap();
        session
            .submit(Command {
                context,
                schema: SCHEMA,
                id: id(1),
                intent: Intent::Press(session.snapshot().view.capture_generation),
            })
            .unwrap();
        let (input, sender) = registrations.take().unwrap();
        let (writer, output) = session.start_playback(session.snapshot().cursor()).unwrap();
        let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip).unwrap();
        encoder.set_bitrate(Bitrate::BitsPerSecond(32000)).unwrap();
        let decoder = Decoder::new(RATE, Channels::Mono).unwrap();
        let mut mixer = Mixer::new(FRAME_MS);
        assert!(mixer.set_gain(id(1), SpeakerGain::UNITY));
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        // Both test frequencies complete whole cycles in one 20 ms frame.
        let tone = std::array::from_fn(|i| (8000.0 * phase(hz, i).sin()) as i16);
        Self {
            session,
            socket,
            input,
            sender,
            encoder,
            decoder,
            mixer,
            writer,
            output,
            tone,
            hz,
        }
    }

    fn transmit(&mut self, now: u64, bytes: &mut [u8; MAX_BYTES]) -> usize {
        assert_eq!(self.input.capture(&self.tone, now - FRAME_MS), 1);
        self.session
            .transmit_next(&mut self.sender, now, |pcm, start| {
                assert_eq!(start, now - FRAME_MS);
                let len = self.encoder.encode(pcm, bytes).unwrap();
                assert_eq!(self.socket.send(&bytes[..len]).unwrap(), len);
                len
            })
            .unwrap()
    }

    fn receive(&mut self, expected: &[u8], index: u16, now: u64) {
        let mut bytes = [0; MAX_BYTES + 1];
        let start = Instant::now();
        let len = loop {
            match self.socket.recv(&mut bytes) {
                Ok(n) => break n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        start.elapsed() < Duration::from_secs(2),
                        "missing local frame"
                    );
                    std::thread::yield_now();
                }
                Err(e) => panic!("local receive failed: {:?}", e.kind()),
            }
        };
        let received = &bytes[..len];
        assert!(received == expected, "unexpected loopback payload");
        assert!(accepts(received));
        let mut decoded = [0; FRAME_SAMPLES];
        let packet = packet::Packet::try_from(received).unwrap();
        let samples = self
            .decoder
            .decode(
                Some(packet),
                decoded.as_mut_slice().try_into().unwrap(),
                false,
            )
            .unwrap();
        assert_eq!(samples, FRAME_SAMPLES);
        assert_eq!(
            self.mixer.push(id(1), index, decoded, now),
            Some(PacketAdmission::Queued)
        );
    }

    fn render(&mut self, now: u64, peer: f64) {
        let mut mixed = [0; FRAME_SAMPLES];
        assert!(self.mixer.mix_due(now, &mut mixed));
        assert!(self.writer.queue(&mixed));
        let mut out = [0; FRAME_SAMPLES];
        assert_eq!(self.output.render(&mut out), FRAME_SAMPLES);
        assert!(out == mixed);
        if now < FRAME_MS + JITTER_DELAY_MS {
            assert!(out.iter().all(|s| *s == 0));
        } else {
            let remote = magnitude(&out, peer);
            assert!(
                remote > 100.0 && remote > 4.0 * magnitude(&out, self.hz),
                "wrong or missing tone at {now} ms"
            );
        }
    }

    fn interrupt(&mut self) {
        assert_eq!(self.mixer.stats(id(1)).unwrap(), Default::default());
        assert!(self.writer.queue(&self.tone));
        let end = FRAMES as u64 * FRAME_MS + JITTER_DELAY_MS;
        assert_eq!(self.input.capture(&self.tone, end), 1);
        self.session.interrupt().unwrap();
        assert!(self
            .session
            .transmit_next(&mut self.sender, end + FRAME_MS, |_, _| ())
            .is_none());
        let mut out = self.tone;
        assert_eq!(self.output.render(&mut out), 0);
        assert!(out.iter().all(|s| *s == 0));
    }
}

fn phase(hz: f64, n: usize) -> f64 {
    std::f64::consts::TAU * hz * n as f64 / SAMPLE_RATE_HZ as f64
}

fn magnitude(pcm: &PcmFrame, hz: f64) -> f64 {
    let (mut real, mut imag) = (0.0, 0.0);
    for (i, sample) in pcm.iter().enumerate() {
        let (sin, cos) = phase(hz, i).sin_cos();
        real += f64::from(*sample) * cos;
        imag += f64::from(*sample) * sin;
    }
    real.hypot(imag) / FRAME_SAMPLES as f64
}

#[test]
fn opus_duplex_over_loopback() {
    assert_eq!(audiopus::version(), "libopus 1.6.1");
    let mut a = Endpoint::new(2, 400.0);
    let mut b = Endpoint::new(3, 900.0);
    a.socket.connect(b.socket.local_addr().unwrap()).unwrap();
    b.socket.connect(a.socket.local_addr().unwrap()).unwrap();
    let mut left = [0; MAX_BYTES];
    let mut right = [0; MAX_BYTES];
    for index in 0..FRAMES + (JITTER_DELAY_MS / FRAME_MS) as usize {
        let now = (index as u64 + 1) * FRAME_MS;
        if index < FRAMES {
            let x = a.transmit(now, &mut left);
            let y = b.transmit(now, &mut right);
            a.receive(&right[..y], index as u16, now);
            b.receive(&left[..x], index as u16, now);
        }
        a.render(now, b.hz);
        b.render(now, a.hz);
    }
    a.interrupt();
    b.interrupt();
}
