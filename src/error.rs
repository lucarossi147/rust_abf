use std::fmt;
use std::io;

/// Errors that can occur while opening or parsing an ABF file.
///
/// Every variant is produced by validated, bounds-checked parsing: malformed
/// or truncated input always yields one of these instead of panicking.
///
/// The enum is `#[non_exhaustive]`: new variants may be added in minor
/// releases, so `match`es on it need a wildcard arm.
///
/// # Examples
///
/// ```
/// use rust_abf::{Abf, AbfError};
/// use std::path::Path;
///
/// let err = Abf::from_file(Path::new("tests/test_abf/wrong_signature.abf")).unwrap_err();
/// assert!(matches!(err, AbfError::InvalidSignature));
/// println!("{err}"); // implements `Display` and `std::error::Error`
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub enum AbfError {
    /// Failed to open or read the file.
    Io(io::Error),
    /// The first 4 bytes are not a recognized ABF signature (`"ABF2"` / `"ABF "`).
    InvalidSignature,
    /// The file has a recognized but unsupported ABF version.
    UnsupportedVersion(String),
    /// A read ran past the end of the file.
    Truncated {
        /// Name of the section being read when the read ran out of bytes.
        section: &'static str,
        /// Byte offset the read started at.
        offset: usize,
    },
    /// A section's header fields are internally inconsistent (e.g. an
    /// offset/count that overflows or an unexpected sample width).
    InvalidSection {
        /// Name of the section with the inconsistent header fields.
        section: &'static str,
        /// Human-readable description of what was inconsistent.
        reason: String,
    },
    /// The file uses a recognized but not-yet-supported feature.
    Unsupported(String),
    /// A sweep index is out of range for the channel's sweep count.
    SweepOutOfRange {
        /// The out-of-range sweep index that was requested.
        sweep: usize,
        /// The channel's actual sweep count.
        sweeps_count: usize,
    },
    /// An output buffer has the wrong length: not the channel's sweep length
    /// for a sweep read, or not the first buffer's length for
    /// `Abf::read_samples_all_channels_into`.
    BufferLengthMismatch {
        /// The buffer length that was expected.
        expected: usize,
        /// The output buffer's actual length.
        actual: usize,
    },
    /// `Abf::read_sweep_all_channels_into` was given a number of output
    /// buffers different from the file's channel count.
    ChannelCountMismatch {
        /// The file's channel count, i.e. the number of buffers expected.
        expected: usize,
        /// The number of output buffers actually passed.
        actual: usize,
    },
    /// A channel index is out of range for the file's channel count.
    ChannelOutOfRange {
        /// The out-of-range channel index that was requested.
        channel: usize,
        /// The file's channel count.
        channel_count: usize,
    },
    /// A window `start..start + len` does not fit in a channel's samples
    /// (its sweeps laid end to end), or `start + len` overflows.
    SampleOutOfRange {
        /// First sample of the requested window.
        start: usize,
        /// Length of the requested window.
        len: usize,
        /// The channel's total number of samples.
        sample_count: usize,
    },
}

impl fmt::Display for AbfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AbfError::Io(e) => write!(f, "I/O error: {e}"),
            AbfError::InvalidSignature => {
                write!(f, "not an ABF file: unrecognized file signature")
            }
            AbfError::UnsupportedVersion(version) => {
                write!(f, "unsupported ABF version: {version}")
            }
            AbfError::Truncated { section, offset } => write!(
                f,
                "file truncated while reading {section} section at offset {offset}"
            ),
            AbfError::InvalidSection { section, reason } => {
                write!(f, "invalid {section} section: {reason}")
            }
            AbfError::Unsupported(reason) => write!(f, "unsupported: {reason}"),
            AbfError::SweepOutOfRange {
                sweep,
                sweeps_count,
            } => write!(
                f,
                "sweep index {sweep} out of range: channel has {sweeps_count} sweep(s)"
            ),
            AbfError::BufferLengthMismatch { expected, actual } => write!(
                f,
                "output buffer length {actual} does not match expected length {expected}"
            ),
            AbfError::ChannelCountMismatch { expected, actual } => write!(
                f,
                "got {actual} output buffer(s) but the file has {expected} channel(s)"
            ),
            AbfError::ChannelOutOfRange {
                channel,
                channel_count,
            } => write!(
                f,
                "channel index {channel} out of range: file has {channel_count} channel(s)"
            ),
            AbfError::SampleOutOfRange {
                start,
                len,
                sample_count,
            } => write!(
                f,
                "samples {start}..{start}+{len} out of range: channel has {sample_count} sample(s)"
            ),
        }
    }
}

impl std::error::Error for AbfError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AbfError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for AbfError {
    fn from(e: io::Error) -> Self {
        AbfError::Io(e)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn display_formats_every_variant() {
        assert_eq!(
            AbfError::Io(io::Error::new(io::ErrorKind::NotFound, "nope")).to_string(),
            "I/O error: nope"
        );
        assert_eq!(
            AbfError::InvalidSignature.to_string(),
            "not an ABF file: unrecognized file signature"
        );
        assert_eq!(
            AbfError::UnsupportedVersion("ABF1".to_string()).to_string(),
            "unsupported ABF version: ABF1"
        );
        assert_eq!(
            AbfError::Truncated {
                section: "adc",
                offset: 42
            }
            .to_string(),
            "file truncated while reading adc section at offset 42"
        );
        assert_eq!(
            AbfError::InvalidSection {
                section: "data",
                reason: "bad width".to_string()
            }
            .to_string(),
            "invalid data section: bad width"
        );
        assert_eq!(
            AbfError::Unsupported("variable-length event-driven sweeps".to_string()).to_string(),
            "unsupported: variable-length event-driven sweeps"
        );
        assert_eq!(
            AbfError::SweepOutOfRange {
                sweep: 5,
                sweeps_count: 3
            }
            .to_string(),
            "sweep index 5 out of range: channel has 3 sweep(s)"
        );
        assert_eq!(
            AbfError::BufferLengthMismatch {
                expected: 10,
                actual: 4
            }
            .to_string(),
            "output buffer length 4 does not match expected length 10"
        );
        assert_eq!(
            AbfError::ChannelCountMismatch {
                expected: 2,
                actual: 1
            }
            .to_string(),
            "got 1 output buffer(s) but the file has 2 channel(s)"
        );
        assert_eq!(
            AbfError::ChannelOutOfRange {
                channel: 4,
                channel_count: 2
            }
            .to_string(),
            "channel index 4 out of range: file has 2 channel(s)"
        );
        assert_eq!(
            AbfError::SampleOutOfRange {
                start: 10,
                len: 5,
                sample_count: 12
            }
            .to_string(),
            "samples 10..10+5 out of range: channel has 12 sample(s)"
        );
    }

    #[test]
    fn from_io_error_wraps_it() {
        let io_err = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        let err: AbfError = io_err.into();
        assert!(matches!(err, AbfError::Io(_)));
    }

    #[test]
    fn source_is_only_set_for_io_errors() {
        use std::error::Error;
        let io_err = AbfError::Io(io::Error::new(io::ErrorKind::NotFound, "nope"));
        assert!(io_err.source().is_some());
        assert!(AbfError::InvalidSignature.source().is_none());
    }
}
