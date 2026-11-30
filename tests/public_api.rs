//! Compile-level check for backlog [10] / issue #15: exercises every
//! intended 0.5.0 public API item (and nothing deprecated), so an
//! accidental widening of the public surface or a broken rename shows up as
//! a compile failure here even if no other test happens to touch it.
#![forbid(unsafe_code)]
#![deny(deprecated)]
// Issue [25a]: `AbfKind`/`FileKind` are `#[non_exhaustive]`, so the wildcard arms
// below are required; on an exhaustive enum they would be unreachable.
#![deny(unreachable_patterns)]

use rust_abf::{Abf, AbfError, AbfKind, FileKind};
use std::path::Path;

const FIXTURE: &str = "tests/test_abf/18425108.abf";

#[test]
fn public_api_surface_compiles_and_behaves() {
    let abf: Abf = Abf::from_file(Path::new(FIXTURE)).expect("open fixture");

    match abf.kind() {
        AbfKind::AbfV1 | AbfKind::AbfV2 => {}
        _ => {}
    }

    let channel_count: usize = abf.channel_count();
    let sweep_count: usize = abf.sweep_count();
    let _sampling_rate: f32 = abf.sampling_rate();
    let _path: &Path = abf.path();
    let _time_iter: Vec<f64> = abf.time_iter().collect();
    let _time_duration: Option<f32> = abf.time_duration();

    for channel_index in 0..channel_count {
        let channel = abf.channel(channel_index).expect("channel exists");
        assert_eq!(channel.index(), channel_index);

        let _uom: Option<&str> = channel.uom();
        let _label: Option<&str> = channel.label();
        let _gain: f32 = channel.gain();
        let _offset: f32 = channel.offset();
        match channel.file_kind() {
            FileKind::I16 | FileKind::F32 => {}
            _ => {}
        }
        let sweep_len: usize = channel.sweep_len();

        for sweep_index in 0..sweep_count {
            let scaled: Result<Vec<f32>, AbfError> = channel.sweep(sweep_index);
            let scaled = scaled.expect("in range");
            assert_eq!(scaled.len(), sweep_len);
            let _raw: Result<Vec<i16>, AbfError> = channel.raw_sweep(sweep_index);

            let mut buf = vec![0.0f32; sweep_len];
            channel
                .read_sweep_into(sweep_index, &mut buf)
                .expect("valid sweep index and buffer length");

            let iter = channel.sweep_iter(sweep_index).expect("in range");
            assert_eq!(iter.len(), sweep_len);
            let raw_iter = channel.raw_sweep_iter(sweep_index).expect("in range");
            assert_eq!(raw_iter.len(), sweep_len);

            let via_abf: Result<Vec<f32>, AbfError> = abf.sweep(channel_index, sweep_index);
            assert_eq!(via_abf.expect("in range"), scaled);
        }

        let _: Vec<Result<Vec<f32>, AbfError>> = channel.sweeps().collect();
    }

    let _: Vec<_> = abf.channels().collect();

    for sweep_index in 0..abf.sweep_count() {
        let all: Result<Vec<Vec<f32>>, AbfError> = abf.sweep_all_channels(sweep_index);
        let all = all.expect("in range");
        let mut buffers: Vec<Vec<f32>> = abf.channels().map(|c| vec![0.0; c.sweep_len()]).collect();
        abf.read_sweep_all_channels_into(sweep_index, &mut buffers)
            .expect("valid buffers");
        assert_eq!(all, buffers);
    }
    let _ = Abf::SINGLE_PASS_MIN_BYTES;

    let err: AbfError = Abf::from_file(Path::new("tests/test_abf/wrong_signature.abf"))
        .expect_err("wrong signature is an error");
    match err {
        AbfError::Io(_)
        | AbfError::InvalidSignature
        | AbfError::UnsupportedVersion(_)
        | AbfError::Truncated { .. }
        | AbfError::InvalidSection { .. }
        | AbfError::Unsupported(_)
        | AbfError::SweepOutOfRange { .. }
        | AbfError::BufferLengthMismatch { .. }
        | AbfError::ChannelCountMismatch { .. }
        | AbfError::ChannelOutOfRange { .. } => {}
        // `AbfError` is `#[non_exhaustive]`: downstream matches need a
        // wildcard so new variants aren't a breaking change.
        _ => {}
    }
}

/// Issue [25]: every sample-reading API reports an out-of-range index as an
/// `AbfError` instead of `None`.
#[test]
fn out_of_range_reads_return_errors() {
    let abf = Abf::from_file(Path::new(FIXTURE)).expect("open fixture");
    let sweeps = abf.sweep_count();
    let channels = abf.channel_count();
    let channel = abf.channel(0).expect("channel 0");

    let is_sweep_err = |e: AbfError| {
        assert!(
            matches!(e, AbfError::SweepOutOfRange { sweep, sweeps_count }
                if sweep == sweeps && sweeps_count == sweeps),
            "{e:?}"
        );
    };
    is_sweep_err(channel.sweep(sweeps).unwrap_err());
    is_sweep_err(channel.raw_sweep(sweeps).unwrap_err());
    is_sweep_err(channel.sweep_iter(sweeps).err().expect("sweep_iter error"));
    is_sweep_err(
        channel
            .raw_sweep_iter(sweeps)
            .err()
            .expect("raw_sweep_iter error"),
    );
    is_sweep_err(abf.sweep(0, sweeps).unwrap_err());
    is_sweep_err(abf.sweep_all_channels(sweeps).unwrap_err());

    let err = abf.sweep(channels, 0).unwrap_err();
    assert!(
        matches!(err, AbfError::ChannelOutOfRange { channel, channel_count }
            if channel == channels && channel_count == channels),
        "{err:?}"
    );
}
