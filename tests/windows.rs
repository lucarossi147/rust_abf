//! Issue [27]: sample-range (window) reads. A window must be bit-identical to
//! the same slice of the channel's sweeps laid end to end.
#![forbid(unsafe_code)]

use rust_abf::{Abf, AbfError};
use std::path::Path;

const FIXTURES: &[&str] = &[
    "tests/test_abf/14o08011_ic_pair.abf",
    "tests/test_abf/18425108.abf",
];

/// Same fixed-seed xorshift64 as `tests/errors.rs`.
struct Xorshift64(u64);

impl Xorshift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Returns a value in `0..bound`. `bound` must be non-zero.
    fn next_below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|x| x.to_bits()).collect()
}

/// Every channel's sweeps laid end to end.
fn all_samples(abf: &Abf) -> Vec<Vec<f32>> {
    abf.channels()
        .map(|c| c.sweeps().flat_map(Result::unwrap).collect())
        .collect()
}

/// Reads `start..start + len` both per channel and for all channels at once
/// and compares each against `full`.
fn check_window(abf: &Abf, full: &[Vec<f32>], start: usize, len: usize, label: &str) {
    let mut outs = vec![vec![f32::NAN; len]; abf.channel_count()];
    abf.read_samples_all_channels_into(start, &mut outs)
        .unwrap();
    for (c, channel) in abf.channels().enumerate() {
        let expected = bits(&full[c][start..start + len]);
        let mut out = vec![f32::NAN; len];
        channel.read_samples_into(start, &mut out).unwrap();
        assert_eq!(bits(&out), expected, "{label} c{c} {start}+{len}");
        assert_eq!(bits(&outs[c]), expected, "{label} all c{c} {start}+{len}");
    }
}

#[test]
fn random_windows_match_the_full_data() {
    for fixture in FIXTURES {
        let abf = Abf::from_file(Path::new(fixture)).unwrap();
        let full = all_samples(&abf);
        let n = full[0].len();
        let mut rng = Xorshift64(0x5EED_2700_0000_0001);
        for _ in 0..40 {
            let len = rng.next_below(n.min(150_000) + 1);
            let start = rng.next_below(n - len + 1);
            check_window(&abf, &full, start, len, fixture);
        }
    }
}

#[test]
fn windows_cross_sweep_boundaries() {
    let abf = Abf::from_file(Path::new("tests/test_abf/14o08011_ic_pair.abf")).unwrap();
    let full = all_samples(&abf);
    let sweep_len = abf.channel(0).unwrap().sweep_len();
    assert!(abf.sweep_count() >= 3);
    // Small (per-channel path) and large (100k frames x 2 channels x 2 bytes
    // = 400 KB, above SINGLE_PASS_MIN_BYTES: single-pass path).
    const _: () = assert!(100_000 * 2 * 2 >= Abf::SINGLE_PASS_MIN_BYTES);
    for len in [10, 1000, 100_000] {
        check_window(&abf, &full, sweep_len - len / 2, len, "boundary 0/1");
        check_window(&abf, &full, 2 * sweep_len - len / 2, len, "boundary 1/2");
    }
    // A window spanning a whole sweep plus both neighbours' edges.
    check_window(&abf, &full, sweep_len - 5, sweep_len + 10, "spans sweep 1");
    // The whole recording at once.
    check_window(&abf, &full, 0, full[0].len(), "everything");
}

#[test]
fn from_bytes_windows_match_from_file() {
    let fixture = "tests/test_abf/14o08011_ic_pair.abf";
    let abf = Abf::from_bytes(std::fs::read(fixture).unwrap()).unwrap();
    let full = all_samples(&abf);
    let sweep_len = abf.channel(0).unwrap().sweep_len();
    check_window(&abf, &full, sweep_len - 50_000, 100_000, fixture);
}

#[test]
fn out_of_range_windows_are_errors_and_leave_buffers_untouched() {
    let abf = Abf::from_file(Path::new("tests/test_abf/14o08011_ic_pair.abf")).unwrap();
    let channel = abf.channel(0).unwrap();
    let n = channel.sweep_len() * abf.sweep_count();

    // A zero-length window at the very end is fine.
    channel.read_samples_into(n, &mut []).unwrap();
    let mut empty = vec![Vec::<f32>::new(); 2];
    abf.read_samples_all_channels_into(n, &mut empty).unwrap();

    for (start, len) in [(n, 1), (n - 1, 2), (n + 1, 0), (usize::MAX, 2)] {
        let mut out = vec![7.0f32; len];
        assert!(
            matches!(
                channel.read_samples_into(start, &mut out),
                Err(AbfError::SampleOutOfRange { start: s, len: l, sample_count })
                    if s == start && l == len && sample_count == n
            ),
            "{start}+{len}"
        );
        assert!(out.iter().all(|&v| v == 7.0));

        let mut outs = vec![vec![7.0f32; len]; 2];
        assert!(
            matches!(
                abf.read_samples_all_channels_into(start, &mut outs),
                Err(AbfError::SampleOutOfRange { start: s, len: l, sample_count })
                    if s == start && l == len && sample_count == n
            ),
            "all {start}+{len}"
        );
        assert!(outs.iter().flatten().all(|&v| v == 7.0));
    }
}

#[test]
fn all_channels_window_rejects_mismatched_buffers() {
    let abf = Abf::from_file(Path::new("tests/test_abf/14o08011_ic_pair.abf")).unwrap();

    let mut one = vec![vec![7.0f32; 4]];
    assert!(matches!(
        abf.read_samples_all_channels_into(0, &mut one),
        Err(AbfError::ChannelCountMismatch {
            expected: 2,
            actual: 1
        })
    ));

    let mut ragged = vec![vec![7.0f32; 4], vec![7.0f32; 3]];
    assert!(matches!(
        abf.read_samples_all_channels_into(0, &mut ragged),
        Err(AbfError::BufferLengthMismatch {
            expected: 4,
            actual: 3
        })
    ));
    assert!(ragged.iter().flatten().all(|&v| v == 7.0));
}
