mod common;

use common::{press, session, submit, Session};
use std::{sync::Barrier, thread};
use ts6_audio::{
    CaptureCallback, CaptureSender, VoiceActivation, FRAME_MS, FRAME_SAMPLES, MAX_CAPTURE_AGE_MS,
    RING_FRAMES,
};
use ts6_session::control::{Intent, Update};

fn config(tail: u8) -> VoiceActivation {
    VoiceActivation::new(1_000, 500, tail).unwrap()
}

fn armed(settings: VoiceActivation) -> (Session, CaptureCallback, CaptureSender) {
    let (mut owner, mut registrations) = session();
    assert!(!owner.snapshot().view.microphone_open);
    assert!(registrations.take_voice_activation(settings).is_none());
    press(&mut owner, 1);
    let (input, sender) = registrations.take_voice_activation(settings).unwrap();
    assert!(registrations.take().is_none());
    (owner, input, sender)
}

fn assert_blocked(owner: &Session, sender: &mut CaptureSender, now: u64) {
    assert!(sender
        .transmit_next(owner, now, |_, _| panic!("unexpected transmission"))
        .is_none());
}

#[test]
fn config_rejects_unreachable_or_ambiguous_thresholds_and_excess_tail() {
    for (open, hold, tail) in [
        (0, 0, 0),
        (1, 0, 0),
        (2, 2, 0),
        (2, 3, 0),
        (32_769, 1, 0),
        (2, 1, 6),
    ] {
        assert!(VoiceActivation::new(open, hold, tail).is_none());
    }
    assert!(VoiceActivation::new(2, 1, 5).is_some());
}

#[test]
fn full_scale_rms_uses_the_whole_frame_and_preserves_signed_pcm() {
    let (owner, mut input, mut sender) = armed(VoiceActivation::new(32_768, 32_767, 0).unwrap());
    let mut frame = [i16::MIN; FRAME_SAMPLES];
    frame[0] = i16::MAX;
    assert_eq!(input.capture(&frame, 0), 0);
    frame[0] = i16::MIN;
    assert_eq!(input.capture(&frame[..96], 20), 0);
    assert_eq!(input.capture(&frame[96..], 22), 1);
    assert_eq!(
        sender.transmit_next(&owner, 40, |pcm, time| (*pcm, time)),
        Some((frame, 20))
    );
    let positive = [i16::MAX; FRAME_SAMPLES];
    assert_eq!(input.capture(&positive, 40), 1);
    assert_eq!(
        sender.transmit_next(&owner, 60, |pcm, _| *pcm),
        Some(positive)
    );
}

#[test]
fn hysteresis_refreshes_only_at_hold_and_tail_expires_exactly() {
    let (owner, mut input, mut sender) = armed(config(2));
    for (i, level) in [0, 999, -1000, 499, -500, 499, 499, 499, 1000]
        .into_iter()
        .enumerate()
    {
        let time = i as u64 * FRAME_MS;
        let expected = (2..=6).contains(&i);
        assert_eq!(
            input.capture(&[level; FRAME_SAMPLES], time),
            usize::from(expected)
        );
        assert_eq!(
            sender.transmit_next(&owner, time, |pcm, ts| (pcm[0], ts)),
            expected.then_some((level, time))
        );
        assert_eq!(sender.is_closed(), i >= 7);
    }
}

#[test]
fn silence_purges_even_a_full_ring_and_loud_pcm_cannot_rearm_it() {
    for (tail, quiet) in [(5, 0), (0, 499)] {
        let (owner, mut input, mut sender) = armed(config(tail));
        let mut burst = [1000; FRAME_SAMPLES * (RING_FRAMES + 2)];
        let start = RING_FRAMES * FRAME_SAMPLES;
        burst[start..start + FRAME_SAMPLES].fill(quiet);
        assert_eq!(input.capture(&burst, 0), RING_FRAMES);
        assert!(sender.is_closed());
        assert_eq!(sender.stats().overrun_frames, 0);
        assert_blocked(&owner, &mut sender, MAX_CAPTURE_AGE_MS);
        assert_eq!(input.capture(&[1000; FRAME_SAMPLES], 120), 0);
    }
}

#[test]
fn local_closure_requires_release_and_a_new_authorized_press() {
    let (mut owner, mut registrations) = session();
    let settings = config(5);
    press(&mut owner, 1);
    let (mut input, mut sender) = registrations.take_voice_activation(settings).unwrap();
    let old = input.registration();
    assert_eq!(input.capture(&[1000; FRAME_SAMPLES], 0), 1);
    assert_eq!(input.capture(&[0; FRAME_SAMPLES], 20), 0);
    // The device can retire the ring but cannot change Control's snapshot.
    assert!(owner.can_transmit_audio(old));
    assert!(sender.is_closed());
    assert_blocked(&owner, &mut sender, 20);
    press(&mut owner, 2);
    assert!(registrations.take_voice_activation(settings).is_none());
    submit(&mut owner, 3, Intent::Release);
    assert!(!owner.can_transmit_audio(old));
    press(&mut owner, 4);
    let (mut fresh, mut fresh_sender) = registrations.take_voice_activation(settings).unwrap();
    assert_ne!(old, fresh.registration());
    assert_eq!(input.capture(&[1000; FRAME_SAMPLES], 40), 0);
    assert_eq!(fresh.capture(&[500; FRAME_SAMPLES], 40), 0);
    assert_eq!(fresh.capture(&[1000; FRAME_SAMPLES], 60), 1);
    assert_eq!(fresh_sender.transmit_next(&owner, 80, |_, ts| ts), Some(60));
}

#[test]
fn overrun_fails_closed_instead_of_replaying_a_backlog() {
    let (owner, mut input, mut sender) = armed(config(2));
    assert_eq!(
        input.capture(&[1000; FRAME_SAMPLES * (RING_FRAMES + 1)], 0),
        RING_FRAMES
    );
    assert_eq!(sender.stats().overrun_frames, 1);
    assert!(sender.is_closed());
    assert_blocked(&owner, &mut sender, MAX_CAPTURE_AGE_MS);
}

#[test]
fn fragmented_capture_tolerates_rounding_and_caps_the_longest_tail() {
    let (owner, mut input, mut sender) = armed(config(5));
    let mut burst = [1; FRAME_SAMPLES * 2];
    burst[..FRAME_SAMPLES].fill(1000);
    assert_eq!(input.capture(&burst[..1], 0), 0);
    assert_eq!(input.capture(&burst[1..], 0), 2);
    for expected in [0, 20] {
        assert_eq!(sender.transmit_next(&owner, 40, |_, ts| ts), Some(expected));
    }
    for time in [40, 60, 80, 100] {
        assert_eq!(input.capture(&[1; FRAME_SAMPLES], time), 1);
        assert_eq!(sender.transmit_next(&owner, time, |_, ts| ts), Some(time));
    }
    assert_eq!(input.capture(&[1; FRAME_SAMPLES], 120), 0);
    assert!(sender.is_closed());
}

#[test]
fn a_slow_device_clock_does_not_close_a_continuous_talk_burst() {
    for sign in [-1i64, 1] {
        let (owner, mut input, mut sender) = armed(config(0));
        for index in 0..=2000 {
            let timestamp = (20 * index + sign * (index / 500)) as u64;
            assert_eq!(
                input.capture(&[1000; FRAME_SAMPLES], timestamp),
                1,
                "frame {index}"
            );
            let sent = sender
                .transmit_next(&owner, timestamp + 20, |_, ts| ts)
                .unwrap();
            // Nominal frame time survives one tick of rounding in either
            // direction. At the next tick, correct accumulated drift.
            let correction = (index / 500 - 1).max(0);
            assert_eq!(sent, (20 * index + sign * correction) as u64);
            assert!(sent.abs_diff(timestamp) <= 1);
        }
    }
}

#[test]
fn drifting_fragmented_streams_stay_open_across_frame_boundaries() {
    for rate in [9999u64, 10001] {
        for length in [47usize, 191, 481, 959, 975] {
            let (owner, mut input, mut sender) = armed(config(0));
            let mut count = 0;
            let mut samples = 0;
            while samples < FRAME_SAMPLES * 1200 {
                let timestamp = (samples as u64 * rate + 4999) / 480_000;
                let published = input.capture(&[1000; 975][..length], timestamp);
                assert!(
                    !sender.is_closed(),
                    "rate {rate} length {length} samples {samples}"
                );
                for _ in 0..published {
                    assert!(sender
                        .transmit_next(&owner, timestamp + 21, |_, _| ())
                        .is_some());
                    count += 1;
                }
                samples += length;
            }
            assert_eq!(count, samples / FRAME_SAMPLES);
        }
    }
}

#[test]
fn quiet_frames_do_not_authorize_a_clock_reset_before_onset() {
    for next in [20, 40, 63, 1000] {
        let (owner, mut input, mut sender) = armed(config(0));
        assert_eq!(input.capture(&[0; FRAME_SAMPLES], 40), 0);
        assert_eq!(input.capture(&[1000; FRAME_SAMPLES], next), 0);
        assert!(sender.is_closed());
        assert_blocked(&owner, &mut sender, next + 20);
    }
}

#[test]
fn early_slice_near_clock_origin_cannot_hide_a_rewind_by_saturation() {
    let (owner, mut input, mut sender) = armed(config(0));
    let half = [1000; FRAME_SAMPLES / 2];
    assert_eq!(input.capture(&half, 1), 0);
    assert_eq!(input.capture(&half, 9), 0);
    assert!(sender.is_closed());
    assert_blocked(&owner, &mut sender, 21);
}

#[test]
fn contiguous_with_the_origin_is_not_enough_if_adjacent_slices_have_a_gap() {
    let (owner, mut input, mut sender) = armed(config(0));
    assert_eq!(input.capture(&[1000; 481], 0), 0);
    assert_eq!(input.capture(&[1000; 192], 9), 0);
    assert_eq!(input.capture(&[1000; 287], 16), 0);
    assert!(sender.is_closed());
    assert_blocked(&owner, &mut sender, 40);
}

#[test]
fn a_fractional_slice_can_precede_the_predicted_frame_by_one_tick() {
    let (owner, mut input, mut sender) = armed(config(0));
    let loud = [1000; FRAME_SAMPLES];
    assert_eq!(input.capture(&loud[..24], 0), 0);
    for i in 0..11 {
        assert_eq!(input.capture(&loud, i * FRAME_MS), 1);
        assert!(sender
            .transmit_next(&owner, i * FRAME_MS + 21, |_, _| ())
            .is_some());
    }
    assert_eq!(input.capture(&loud[..937], 220), 1);
    assert_eq!(input.capture(&loud[..959], 239), 1);
    assert!(!sender.is_closed());
    for _ in 0..2 {
        assert!(sender.transmit_next(&owner, 260, |_, _| ()).is_some());
    }
}

#[test]
fn one_tick_of_clock_rounding_cannot_change_the_second_frame_deadline() {
    for split in [19, 20, 21] {
        for now in [100, 101] {
            let (owner, mut input, mut sender) = armed(config(0));
            input.capture(&[1000; 480], 0);
            input.capture(&[1000; 480], 10);
            input.capture(&[1000; 960], split);
            assert_eq!(
                sender.transmit_next(&owner, now, |_, ts| ts),
                (now == 100).then_some(20)
            );
        }
    }
}

#[test]
fn an_extra_callback_cannot_extend_a_frame_deadline_by_one_millisecond() {
    for split in [false, true] {
        let (owner, mut input, mut sender) = armed(config(0));
        input.capture(&[1000; 480], 0);
        if split {
            input.capture(&[1000; 480], 10);
            input.capture(&[1000; 960], 21);
        } else {
            input.capture(&[1000; 1440], 10);
        }
        assert!(!sender.is_closed());
        assert_blocked(&owner, &mut sender, 101);
        assert_eq!(sender.stats().expired_frames, 2);
    }
}

#[test]
fn every_split_preserves_the_inclusive_send_deadline() {
    let samples = [1000; FRAME_SAMPLES * 2];
    for split in 0..=samples.len() {
        let (owner, mut input, mut sender) = armed(config(0));
        input.capture(&samples[..split], 0);
        input.capture(&samples[split..], (split / 48) as u64);
        assert_eq!(
            sender.transmit_next(&owner, MAX_CAPTURE_AGE_MS + 20, |_, ts| ts),
            Some(20),
            "split {split}"
        );
        assert_eq!(sender.stats().expired_frames, 1);
    }
}

#[test]
fn a_frame_started_partway_through_a_callback_already_has_an_anchor() {
    for (middle, next) in [(29, 38), (31, 42)] {
        let (owner, mut input, mut sender) = armed(config(1));
        assert_eq!(input.capture(&[1000; 1440], 0), 1);
        assert_eq!(input.capture(&[1000; 480], middle), 1);
        assert_eq!(input.capture(&[499; FRAME_SAMPLES], next), 0);
        assert!(sender.is_closed());
        assert_blocked(&owner, &mut sender, 121);
    }
}

#[test]
fn a_split_cannot_grant_a_second_tick_of_continuity_tolerance() {
    for start in [20, 40] {
        for split in [false, true] {
            for (middle, next) in [(9, 18), (11, 22)] {
                let (owner, mut input, mut sender) = armed(config(1));
                let loud = [1000; FRAME_SAMPLES];
                if start == 40 {
                    assert_eq!(input.capture(&loud, 20), 1);
                }
                if split {
                    assert_eq!(input.capture(&loud[..480], start), 0);
                    assert_eq!(input.capture(&loud[480..], start + middle), 1);
                } else {
                    assert_eq!(input.capture(&loud, start), 1);
                }
                assert_eq!(input.capture(&[499; FRAME_SAMPLES], start + next), 0);
                assert!(sender.is_closed());
                assert_blocked(&owner, &mut sender, start + next + 20);
            }
        }
    }
}

#[test]
fn a_fragment_must_fit_on_the_clock_even_when_the_frame_anchor_fits() {
    for queued in [false, true] {
        let (owner, mut input, mut sender) = armed(config(1));
        if queued {
            assert_eq!(input.capture(&[1000; FRAME_SAMPLES], u64::MAX - 40), 1);
        }
        assert_eq!(input.capture(&[1000; 481], u64::MAX - 20), 0);
        assert!(!sender.is_closed());
        assert_eq!(input.capture(&[1000; 479], u64::MAX - 8), 0);
        assert!(sender.is_closed());
        assert_blocked(&owner, &mut sender, u64::MAX);
    }
    let (owner, mut input, mut sender) = armed(config(1));
    assert_eq!(input.capture(&[1000; 481], u64::MAX - 20), 0);
    assert_eq!(input.capture(&[1000; 479], u64::MAX - 10), 1);
    assert_eq!(
        sender.transmit_next(&owner, u64::MAX, |_, ts| ts),
        Some(u64::MAX - 20)
    );
}

#[test]
fn an_old_onset_cannot_enable_quiet_audio_after_a_clock_gap_or_wrap() {
    for (start, next) in [(0, 1000), (40, 20), (u64::MAX - 39, u64::MAX - 19)] {
        let (owner, mut input, mut sender) = armed(config(5));
        assert_eq!(input.capture(&[1000; FRAME_SAMPLES], start), 1);
        assert!(!sender.is_closed());
        assert_eq!(input.capture(&[499; FRAME_SAMPLES], next), 0);
        assert!(sender.is_closed());
        assert_blocked(&owner, &mut sender, next);
    }
}

#[test]
fn sender_still_checks_identity_future_and_expired_audio() {
    let (owner, mut input, mut sender) = armed(config(0));
    let (other, _, _) = armed(config(0));
    assert_eq!(input.capture(&[1000; FRAME_SAMPLES * 3], 10), 3);
    assert_blocked(&other, &mut sender, 10);
    assert_blocked(&owner, &mut sender, 9);
    assert_eq!(sender.stats().expired_frames, 3);
    assert_eq!(input.capture(&[1000; FRAME_SAMPLES], 70), 1);
    assert_blocked(&owner, &mut sender, 71 + MAX_CAPTURE_AGE_MS);
    assert_eq!(sender.stats().expired_frames, 4);
}

#[test]
fn mode_and_threshold_changes_require_fresh_registrations() {
    let (mut owner, mut registrations) = session();
    press(&mut owner, 1);
    let (mut ptt, mut ptt_sender) = registrations.take().unwrap();
    assert_eq!(ptt.capture(&[0; FRAME_SAMPLES], 0), 1);
    assert_eq!(
        ptt_sender.transmit_next(&owner, 0, |pcm, _| pcm[0]),
        Some(0)
    );
    assert_eq!(ptt.capture(&[1; FRAME_SAMPLES], 20), 1);
    submit(&mut owner, 2, Intent::Release);
    assert!(registrations.take_voice_activation(config(1)).is_none());

    press(&mut owner, 3);
    let (mut old, mut old_sender) = registrations.take_voice_activation(config(1)).unwrap();
    assert_ne!(old.registration(), ptt.registration());
    assert_blocked(&owner, &mut ptt_sender, 40);
    assert_eq!(old.capture(&[1000; FRAME_SAMPLES + 1], 40), 1);
    submit(&mut owner, 4, Intent::Mute);
    press(&mut owner, 5);
    let higher = VoiceActivation::new(2000, 500, 0).unwrap();
    let (mut new, mut new_sender) = registrations.take_voice_activation(higher).unwrap();
    assert_eq!(old.capture(&[2000; FRAME_SAMPLES], 60), 0);
    assert_blocked(&owner, &mut old_sender, 60);
    assert_eq!(new.capture(&[1000; FRAME_SAMPLES], 60), 0);
    assert_eq!(new.capture(&[2000; FRAME_SAMPLES], 80), 1);
    submit(&mut owner, 6, Intent::Release);
    press(&mut owner, 7);
    let (mut ptt, mut ptt_sender) = registrations.take().unwrap();
    assert_blocked(&owner, &mut new_sender, 100);
    assert_eq!(ptt.capture(&[1; FRAME_SAMPLES], 100), 1);
    assert_eq!(
        ptt_sender.transmit_next(&owner, 100, |pcm, _| pcm[0]),
        Some(1)
    );
}

#[test]
fn revocation_or_sender_drop_racing_capture_is_terminal() {
    for action in 0..5 {
        let (mut owner, mut registrations) = session();
        press(&mut owner, 1);
        let (mut input, sender) = registrations.take_voice_activation(config(5)).unwrap();
        let token = input.registration();
        let loud = [1000; FRAME_SAMPLES];
        assert_eq!(input.capture(&loud, 0), 1);
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            // Unwinding the owner also disconnects the waiting callback.
            let (retired, wait) = std::sync::mpsc::channel();
            let sync = &barrier;
            let worker = scope.spawn(move || {
                sync.wait();
                input.capture(&loud, 20);
                wait.recv().unwrap();
                assert_eq!(input.capture(&loud, 40), 0);
                input
            });
            let mut sender = Some(sender);
            let ctx = owner.snapshot().context;
            barrier.wait();
            match action {
                0 => owner.interrupt(),
                1 => submit(&mut owner, 2, Intent::Mute),
                2 => submit(&mut owner, 2, Intent::Deafen(true)),
                3 => owner.update(ctx, 3, Update::MicPermission(false)).unwrap(),
                _ => drop(sender.take()),
            }
            retired.send(()).unwrap();
            let _input = worker.join().unwrap();
            if let Some(mut sender) = sender {
                assert!(!owner.can_transmit_audio(token));
                assert!(sender.is_closed());
                assert_blocked(&owner, &mut sender, 40);
            }
        });
        match action {
            2 => submit(&mut owner, 3, Intent::Deafen(false)),
            3 => owner
                .update(owner.snapshot().context, 4, Update::MicPermission(true))
                .unwrap(),
            4 => submit(&mut owner, 3, Intent::Release),
            _ => {}
        }
        assert!(registrations.take_voice_activation(config(5)).is_none());
        press(&mut owner, 4);
        let (mut fresh, mut sender) = registrations.take_voice_activation(config(5)).unwrap();
        assert_ne!(token, fresh.registration());
        assert_eq!(fresh.capture(&[500; FRAME_SAMPLES], 60), 0);
        assert_eq!(fresh.capture(&loud, 80), 1);
        drop(fresh);
        assert_blocked(&owner, &mut sender, 80);
    }
}

#[test]
fn split_frame_discontinuity_blocks_onset_and_retires_the_backlog() {
    for queued in [false, true] {
        for second in [21, 45, u64::MAX] {
            let (owner, mut input, mut sender) = armed(config(1));
            if queued {
                assert_eq!(input.capture(&[1000; FRAME_SAMPLES], 0), 1);
            }
            let half = [1000; FRAME_SAMPLES / 2];
            assert_eq!(input.capture(&half, 20), 0);
            assert_eq!(input.capture(&half, second), 0);
            assert!(sender.is_closed());
            assert_blocked(&owner, &mut sender, 55);
        }
    }
}

#[test]
fn fragmented_onset_allows_rounding_within_a_millisecond() {
    for second in [29, 30, 31] {
        let (owner, mut input, mut sender) = armed(config(0));
        let half = [1000; FRAME_SAMPLES / 2];
        assert_eq!(input.capture(&half, 20), 0);
        assert_eq!(input.capture(&half, second), 1);
        assert_eq!(sender.transmit_next(&owner, 40, |_, ts| ts), Some(20));
    }
}

#[test]
fn fractional_callback_boundaries_cannot_compound_rounding() {
    // Continuous input beginning half a millisecond after clock origin.
    let (owner, mut input, mut sender) = armed(config(0));
    assert_eq!(input.capture(&[1000; 12], 0), 0);
    assert_eq!(input.capture(&[1000; 972], 0), 1);
    assert_eq!(input.capture(&[1000; 936], 21), 1);
    assert!(!sender.is_closed());
    for _ in 0..2 {
        assert!(sender.transmit_next(&owner, 45, |_, _| ()).is_some());
    }
}

#[test]
fn first_fragment_after_a_gap_retires_queued_audio_immediately() {
    for count in [1, 480, 959] {
        let (owner, mut input, mut sender) = armed(config(5));
        assert_eq!(input.capture(&[1000; FRAME_SAMPLES], 0), 1);
        assert_eq!(input.capture(&[1000; FRAME_SAMPLES][..count], 40), 0);
        assert!(sender.is_closed());
        assert_blocked(&owner, &mut sender, 50);
    }
}
