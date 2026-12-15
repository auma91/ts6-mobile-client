use super::*;
use ts6_audio::{capture_source, CaptureRegistrations, CaptureSource, FRAME_SAMPLES};

type Endpoint = Session<MockTransport, CaptureSource, FakeClock>;

fn endpoint() -> (Endpoint, CaptureRegistrations) {
    let (source, registrations) = capture_source();
    let session = Session::open(
        Control::ready(
            candidate(),
            id(4),
            &keys(candidate()),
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
                id(4),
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
    let generation = session.snapshot().view.capture_generation;
    session
        .submit(command(context, 1, Intent::Press(generation)))
        .unwrap();
    (session, registrations)
}

#[test]
fn two_rust_sessions_exchange_pcm_only_from_their_own_capture() {
    let (a, mut ar) = endpoint();
    let (b, mut br) = endpoint();
    let (mut ac, mut at) = ar.take().unwrap();
    let (mut bc, mut bt) = br.take().unwrap();
    let (mut aw, mut ao) = a.start_playback(a.snapshot().cursor()).unwrap();
    let (mut bw, mut bo) = b.start_playback(b.snapshot().cursor()).unwrap();
    let left = [213; FRAME_SAMPLES];
    let right = [-782; FRAME_SAMPLES];
    assert_eq!(ac.capture(&left, 20), 1);
    assert_eq!(bc.capture(&right, 20), 1);
    assert_eq!(a.transmit_next(&mut bt, 40, |_, _| panic!()), None::<()>);
    assert_eq!(
        a.transmit_next(&mut at, 40, |pcm, ms| (bw.queue(pcm), ms)),
        Some((true, 20))
    );
    assert_eq!(
        b.transmit_next(&mut bt, 40, |pcm, ms| (aw.queue(pcm), ms)),
        Some((true, 20))
    );
    let mut out = [0; FRAME_SAMPLES];
    assert_eq!(ao.render(&mut out), out.len());
    assert_eq!(out, right);
    assert_eq!(bo.render(&mut out), out.len());
    assert_eq!(out, left);
    a.submit(command(a.snapshot().context, 2, Intent::Mute))
        .unwrap();
    assert_eq!(ac.capture(&left, 40), 0);
    assert!(aw.queue(&right));
    assert_eq!(ao.render(&mut out), out.len());
    assert_eq!(out, right);
}

#[test]
fn replacement_retires_only_the_old_stream_and_stale_interrupts_are_ignored() {
    let (s, _) = endpoint();
    let cursor = s.snapshot().cursor();
    let (mut old, mut previous) = s.start_playback(cursor).unwrap();
    let pcm = [57; FRAME_SAMPLES];
    assert!(old.queue(&pcm));
    let (mut writer, mut current) = s.start_playback(cursor).unwrap();
    assert!(!old.queue(&pcm));
    let mut out = pcm;
    assert_eq!(previous.render(&mut out), 0);
    assert_eq!(out, [0; FRAME_SAMPLES]);
    assert!(writer.queue(&pcm));
    assert_eq!(
        s.update(cursor.context, 2, Update::Interrupted),
        Err(Error::Duplicate)
    );
    assert_eq!(current.render(&mut out), out.len());
    assert_eq!(out, pcm);
    assert!(writer.queue(&pcm));
    drop(s);
    assert!(!writer.queue(&pcm));
    assert_eq!(current.render(&mut out), 0);
    assert_eq!(out, [0; FRAME_SAMPLES]);
}

#[test]
fn revoke_queued_capture_and_partial_playback_even_with_endpoints_retained() {
    for event in 0..7 {
        let (s, mut registrations) = endpoint();
        let (mut capture, mut sender) = registrations.take().unwrap();
        let cursor = s.snapshot().cursor();
        let (mut writer, mut playback) = s.start_playback(cursor).unwrap();
        let pcm = [42; FRAME_SAMPLES];
        assert_eq!(capture.capture(&pcm, 0), 1);
        assert!(writer.queue(&pcm));
        assert!(writer.queue(&pcm));
        assert_eq!(playback.render(&mut [0; 8]), 8);
        let c = cursor.context;
        match event {
            0 => s.interrupt().unwrap(),
            1 => s.update(c, 3, Update::Interrupted).unwrap(),
            2 => s.update(c, 3, Update::Placement(id(8))).unwrap(),
            3 => s.update(c, 3, Update::Lost).unwrap(),
            4 => s.submit(command(c, 2, Intent::Deafen(true))).unwrap(),
            5 => {
                ready(s.close());
            }
            _ => assert_eq!(
                s.update(c, 3, Update::MoveConfirmed(id(20), id(8))),
                Err(Error::WrongTarget)
            ),
        }
        assert!(s.start_playback(cursor).is_err());
        assert_eq!(
            s.transmit_next(&mut sender, 20, |_, _| panic!()),
            None::<()>
        );
        assert!(!writer.queue(&pcm));
        let mut out = pcm;
        assert_eq!(playback.render(&mut out), 0);
        assert_eq!(out, [0; FRAME_SAMPLES]);
        if matches!(event, 3..=5) {
            assert!(s.start_playback(s.snapshot().cursor()).is_err());
        }
    }
}
