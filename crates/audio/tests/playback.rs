use ts6_audio::{playback, FRAME_SAMPLES};

#[test]
fn playback_silences_underrun_and_discards_pcm_on_stop() {
    let (mut writer, mut callback) = playback();
    assert!(writer.queue(&[42; FRAME_SAMPLES]));

    let mut output = [99; FRAME_SAMPLES + 17];
    assert_eq!(callback.render(&mut output), FRAME_SAMPLES);
    assert_eq!(&output[..FRAME_SAMPLES], &[42; FRAME_SAMPLES]);
    assert_eq!(&output[FRAME_SAMPLES..], &[0; 17]);
    assert_eq!(writer.stats().underrun_samples, 17);

    assert!(writer.queue(&[7; FRAME_SAMPLES]));
    assert_eq!(callback.render(&mut output[..10]), 10);
    writer.stop();
    assert!(!writer.queue(&[8; FRAME_SAMPLES]));
    assert_eq!(callback.render(&mut output), 0);
    assert_eq!(output, [0; FRAME_SAMPLES + 17]);
    assert_eq!(writer.stats().underrun_samples, 17);
}
