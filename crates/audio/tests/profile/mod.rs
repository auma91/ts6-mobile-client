use ts6_audio::FRAME_MS;

/// Exactly three isolated losses per hundred frames, with 0..=30 ms arrival
/// jitter. Anchor the first packet to make the playout deadline unambiguous.
pub fn arrivals(frames: u16, mut seed: u32) -> (Vec<bool>, Vec<(u64, u16)>) {
    assert_eq!(frames % 100, 0);
    let mut random = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 16
    };
    let mut lost = vec![false; frames as usize];
    // Keep lost frames apart so each has a received predecessor.
    for block in 0..frames as usize / 100 {
        for offset in [10, 40, 70] {
            lost[block * 100 + offset + random() as usize % 20] = true;
        }
    }
    let mut packets: Vec<_> = (0..frames)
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
    assert!(packets
        .iter()
        .any(|&(arrival, seq)| arrival == u64::from(seq) * FRAME_MS + 30));
    (lost, packets)
}
