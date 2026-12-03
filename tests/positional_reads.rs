//! Backlog [21] / issue #43: `Abf::from_file` reads the file with positional
//! reads instead of a memory map.
#![forbid(unsafe_code)]

use rust_abf::{Abf, AbfError};
use std::io::ErrorKind;
use std::path::Path;

const FIXTURES: [&str; 2] = [
    "tests/test_abf/18425108.abf",
    "tests/test_abf/14o08011_ic_pair.abf",
];

fn open_both(path: &str) -> (Abf, Abf) {
    let from_file = Abf::from_file(Path::new(path)).unwrap();
    let from_bytes = Abf::from_bytes(std::fs::read(path).unwrap()).unwrap();
    (from_file, from_bytes)
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|x| x.to_bits()).collect()
}

#[test]
fn from_file_reads_exactly_what_from_bytes_reads() {
    for path in FIXTURES {
        let (file, bytes) = open_both(path);
        assert_eq!(file.sweep_count(), bytes.sweep_count());
        for (a, b) in file.channels().zip(bytes.channels()) {
            for sweep in 0..file.sweep_count() {
                let expected = bits(&b.sweep(sweep).unwrap());
                assert_eq!(bits(&a.sweep(sweep).unwrap()), expected, "{path} {sweep}");
                let mut out = vec![0.0; a.sweep_len()];
                a.read_sweep_into(sweep, &mut out).unwrap();
                assert_eq!(bits(&out), expected);
                let iter: Vec<f32> = a
                    .sweep_iter(sweep)
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(bits(&iter), expected);
                assert_eq!(a.raw_sweep(sweep).ok(), b.raw_sweep(sweep).ok());
                let raw_iter: Option<Vec<i16>> = a
                    .raw_sweep_iter(sweep)
                    .ok()
                    .map(|it| it.collect::<Result<_, _>>().unwrap());
                assert_eq!(raw_iter, b.raw_sweep(sweep).ok());
            }
        }
        for sweep in 0..file.sweep_count() {
            let expected: Vec<Vec<u32>> = bytes
                .sweep_all_channels(sweep)
                .unwrap()
                .iter()
                .map(|c| bits(c))
                .collect();
            let all: Vec<Vec<u32>> = file
                .sweep_all_channels(sweep)
                .unwrap()
                .iter()
                .map(|c| bits(c))
                .collect();
            assert_eq!(all, expected, "{path} {sweep}");
            let mut outs: Vec<Vec<f32>> =
                file.channels().map(|c| vec![0.0; c.sweep_len()]).collect();
            file.read_sweep_all_channels_into(sweep, &mut outs).unwrap();
            let into: Vec<Vec<u32>> = outs.iter().map(|c| bits(c)).collect();
            assert_eq!(into, expected);
        }
    }
}

/// Shrinking the file after it was opened must not panic (with a memory map
/// this is a SIGBUS on Linux and a sharing violation on Windows), and since
/// [26] samples that can no longer be read are an `Err`, never zeros.
#[test]
fn a_file_truncated_after_open_is_an_error_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shrinks.abf");
    std::fs::copy(FIXTURES[1], &path).unwrap();
    let abf = Abf::from_file(&path).unwrap();
    let channel = abf.channel(0).unwrap();
    let last = abf.sweep_count() - 1;
    assert!(channel.sweep(last).is_ok());

    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(4096).unwrap();
    drop(file);

    let is_eof = |e: AbfError| matches!(e, AbfError::Io(e) if e.kind() == ErrorKind::UnexpectedEof);
    assert!(is_eof(channel.sweep(last).unwrap_err()));
    assert!(is_eof(channel.raw_sweep(last).unwrap_err()));
    let mut items = channel.sweep_iter(last).unwrap();
    assert_eq!(items.len(), channel.sweep_len());
    assert!(items.all(|r| is_eof(r.unwrap_err())));
    let mut window = vec![1.0; 100];
    assert!(is_eof(
        channel.read_samples_into(0, &mut window).unwrap_err()
    ));
    let mut outs: Vec<Vec<f32>> = abf.channels().map(|c| vec![1.0; c.sweep_len()]).collect();
    assert!(is_eof(
        abf.read_sweep_all_channels_into(last, &mut outs)
            .unwrap_err()
    ));
}

#[test]
fn abf_is_still_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Abf>();
}
