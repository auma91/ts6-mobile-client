use std::num::NonZeroU64;
use ts6_audio::{
    playback, Mixer, PacketAdmission, SpeakerGain, FRAME_MS, FRAME_SAMPLES, JITTER_DELAY_MS,
    MAX_SPEAKERS,
};

fn id(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

#[test]
fn jitter_reorders_across_wrap_and_conceals_one_missing_frame() {
    let mut mixer = Mixer::new(0);
    let speaker = id(1);
    assert!(mixer.set_gain(speaker, SpeakerGain::UNITY));
    assert_eq!(
        mixer.push(speaker, 0, [1000; FRAME_SAMPLES], 0),
        Some(PacketAdmission::Queued)
    );
    assert_eq!(
        mixer.push(speaker, u16::MAX, [400; FRAME_SAMPLES], 15),
        Some(PacketAdmission::Queued)
    );
    assert_eq!(
        mixer.push(speaker, u16::MAX, [900; FRAME_SAMPLES], 18),
        Some(PacketAdmission::Duplicate)
    );
    assert_eq!(
        mixer.push(speaker, 10, [9; FRAME_SAMPLES], 20),
        Some(PacketAdmission::OutsideWindow)
    );
    assert_eq!(
        mixer.push(speaker, 3, [2000; FRAME_SAMPLES], 32),
        Some(PacketAdmission::Queued)
    );
    let mut output = [77; FRAME_SAMPLES];
    for (time, sample) in [
        (20, 0),
        (40, 400),
        (60, 1000),
        (80, 500),
        (100, 0),
        (120, 2000),
    ] {
        assert!(mixer.mix_due(time, &mut output));
        assert_eq!(output, [sample; FRAME_SAMPLES]);
        assert!(!mixer.mix_due(time, &mut output));
    }
    assert_eq!(
        mixer.push(speaker, 1, [2000; FRAME_SAMPLES], 125),
        Some(PacketAdmission::Late)
    );
    let stats = mixer.stats(speaker).unwrap();
    assert_eq!(stats.duplicate_frames, 1);
    assert_eq!(stats.outside_window_frames, 1);
    assert_eq!(stats.lost_frames, 2);
    assert_eq!(stats.concealed_frames, 1);
    assert_eq!(stats.late_frames, 1);
}

#[test]
fn late_packet_and_missed_worker_deadlines_do_not_replay() {
    let mut mixer = Mixer::new(0);
    let speaker = id(1);
    assert!(mixer.set_gain(speaker, SpeakerGain::UNITY));
    assert_eq!(
        mixer.push(speaker, 0, [1000; FRAME_SAMPLES], 0),
        Some(PacketAdmission::Queued)
    );
    assert_eq!(
        mixer.push(speaker, 1, [4; FRAME_SAMPLES], 61),
        Some(PacketAdmission::Late)
    );
    assert_eq!(
        mixer.push(speaker, 2, [2000; FRAME_SAMPLES], 60),
        Some(PacketAdmission::Queued)
    );
    assert_eq!(
        mixer.push(speaker, 3, [3000; FRAME_SAMPLES], 80),
        Some(PacketAdmission::Queued)
    );
    let mut output = [0; FRAME_SAMPLES];
    assert!(mixer.mix_due(99, &mut output));
    assert_eq!(output, [2000; FRAME_SAMPLES]);
    assert!(mixer.mix_due(100, &mut output));
    assert_eq!(output, [3000; FRAME_SAMPLES]);
    assert_eq!(mixer.stats(speaker).unwrap().missed_deadlines, 2);
    assert!(mixer.mix_due(220, &mut output));
    assert_eq!(output, [0; FRAME_SAMPLES]);
    assert_eq!(mixer.stats(speaker).unwrap().missed_deadlines, 7);
}

#[test]
fn mixing_saturates_after_sum_and_deafen_discards_playout() {
    let mut mixer = Mixer::new(0);
    let first = id(1);
    let second = id(2);
    let third = id(3);
    assert!(mixer.set_gain(first, SpeakerGain::from_percent(200).unwrap()));
    assert!(mixer.set_gain(second, SpeakerGain::from_percent(50).unwrap()));
    assert!(mixer.set_gain(third, SpeakerGain::UNITY));
    assert!(SpeakerGain::from_percent(201).is_none());

    // Verify positive saturation, negative saturation and cancellation.
    let frame = |values: [i16; 3]| std::array::from_fn(|i| values[i % 3]);
    mixer.push(first, 0, frame([30_000, i16::MIN, 20_000]), 0);
    mixer.push(second, 0, frame([20_000, -20_000, 2000]), 0);
    mixer.push(third, 0, frame([10_000, -10_000, -30_000]), 0);
    let mut output = [0; FRAME_SAMPLES];
    assert!(mixer.mix_due(40, &mut output));
    assert_eq!(output, frame([i16::MAX, i16::MIN, 11_000]));

    let (mut writer, mut callback) = playback();
    assert!(writer.queue(&output));
    mixer.push(first, 1, [999; FRAME_SAMPLES], 45);
    writer.stop();
    mixer.reset_playout(50);
    assert_eq!(callback.render(&mut output), 0);
    assert_eq!(output, [0; FRAME_SAMPLES]);
    assert!(mixer.mix_due(80, &mut output));
    assert_eq!(output, [0; FRAME_SAMPLES]);
    assert!(mixer.set_gain(third, SpeakerGain::MUTED));
    mixer.push(first, 5, [100; FRAME_SAMPLES], 80);
    mixer.push(third, 5, [100; FRAME_SAMPLES], 80);
    assert!(mixer.mix_due(130, &mut output));
    assert_eq!(output, [200; FRAME_SAMPLES]);
}

#[test]
fn speaker_slots_are_bounded_and_reusable() {
    let mut mixer = Mixer::new(0);
    for speaker in 1..=MAX_SPEAKERS as u64 {
        assert!(mixer.set_gain(id(speaker), SpeakerGain::UNITY));
    }
    let new = id(MAX_SPEAKERS as u64 + 1);
    assert!(!mixer.set_gain(new, SpeakerGain::UNITY));
    assert!(mixer.push(new, 0, [10; FRAME_SAMPLES], 0).is_none());
    assert!(mixer.set_gain(id(1), SpeakerGain::MUTED));
    mixer.remove(id(1));
    assert!(mixer.set_gain(new, SpeakerGain::UNITY));
    assert!(mixer.stats(id(1)).is_none());
}

#[test]
fn seeded_jitter_and_three_percent_loss_keep_the_playout_cadence() {
    const FRAMES: u16 = 1000;
    let mut mixer = Mixer::new(0);
    let speaker = id(1);
    mixer.set_gain(speaker, SpeakerGain::UNITY);
    let mut seed = 42_u32;
    let mut random = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 16
    };
    let mut lost = [false; FRAMES as usize];
    // Keep lost frames apart so each has one audible predecessor.
    for block in 0..FRAMES as usize / 100 {
        for offset in [10, 40, 70] {
            lost[block * 100 + offset + random() as usize % 20] = true;
        }
    }
    let mut packets: Vec<_> = (0..FRAMES)
        .filter(|sequence| !lost[usize::from(*sequence)])
        .map(|sequence| {
            let jitter = if sequence == 0 {
                0
            } else {
                u64::from(random() % 31)
            };
            (u64::from(sequence) * FRAME_MS + jitter, sequence)
        })
        .collect();
    packets.sort_unstable();
    assert!(packets.windows(2).any(|pair| pair[0].1 > pair[1].1));
    let mut packets = packets.into_iter().peekable();
    let mut output = [0; FRAME_SAMPLES];
    for time in 0..JITTER_DELAY_MS + u64::from(FRAMES) * FRAME_MS {
        while packets.peek().is_some_and(|packet| packet.0 == time) {
            let (arrival, sequence) = packets.next().unwrap();
            assert_eq!(
                mixer.push(
                    speaker,
                    sequence,
                    [2 * (sequence as i16 + 1); FRAME_SAMPLES],
                    arrival
                ),
                Some(PacketAdmission::Queued)
            );
        }
        if mixer.mix_due(time, &mut output) && time >= JITTER_DELAY_MS {
            let sequence = ((time - JITTER_DELAY_MS) / FRAME_MS) as usize;
            let expected = if lost[sequence] {
                sequence as i16
            } else {
                2 * (sequence as i16 + 1)
            };
            assert_eq!(output, [expected; FRAME_SAMPLES]);
        }
    }
    let stats = mixer.stats(speaker).unwrap();
    assert_eq!(stats.lost_frames, 30);
    assert_eq!(stats.concealed_frames, 30);
    assert_eq!(stats.missed_deadlines, 0);
}
