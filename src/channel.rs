use crate::decode::{decode, le_f32, le_i16};
use crate::error::AbfError;
use crate::storage::{Storage, CHUNK_BYTES};
use std::fmt;
use std::io;
use std::ops::Range;
use std::sync::Arc;

/// The on-disk sample representation of a channel, mirroring ABF2's `nDataFormat`
/// header field (`0` => int16, anything else => float32).
///
/// The enum is `#[non_exhaustive]`: new variants may be added in minor
/// releases, so `match`es on it need a wildcard arm.
///
/// # Examples
///
/// ```
/// use rust_abf::{Abf, FileKind};
/// use std::path::Path;
///
/// let abf = Abf::from_file(Path::new("tests/test_abf/18425108.abf")).unwrap();
/// let channel = abf.channel(0).unwrap();
/// match channel.file_kind() {
///     FileKind::I16 => assert!(channel.raw_sweep(0).is_ok()),
///     FileKind::F32 => assert!(channel.raw_sweep(0).is_err()),
///     _ => {}
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileKind {
    /// Samples are stored as `i16`, scaled by `gain`/`offset` to produce
    /// physical units (see [`Channel::sweep`]).
    I16,
    /// Samples are stored as `f32`, already in physical units.
    F32,
}

impl FileKind {
    pub(crate) fn sample_width(self) -> usize {
        match self {
            FileKind::I16 => 2,
            FileKind::F32 => 4,
        }
    }
}

/// Where a channel's samples live in the backing [`Storage`], and how to
/// find them: they are interleaved with `channel_count - 1` other channels'
/// samples starting at `data_offset`, so the channel's `j`-th sample (across
/// all sweeps) lives at byte offset
/// `data_offset + (j * channel_count + channel_index) * file_kind.sample_width()`.
pub(crate) struct ChannelLayout {
    pub(crate) storage: Arc<Storage>,
    pub(crate) data_offset: usize,
    pub(crate) channel_index: usize,
    pub(crate) channel_count: usize,
    pub(crate) samples_per_channel: usize,
    pub(crate) file_kind: FileKind,
}

/// A single channel's metadata plus a lazy view into its samples.
///
/// No sample data is copied at construction time: every sweep is decoded
/// on demand, straight out of the shared `Storage`, when
/// [`Channel::sweep`] or [`Channel::raw_sweep`] is called. A `Channel` is
/// obtained from an [`crate::Abf`] via [`crate::Abf::channel`] or
/// [`crate::Abf::channels`].
///
/// # Examples
///
/// ```
/// use rust_abf::Abf;
/// use std::path::Path;
///
/// let abf = Abf::from_file(Path::new("tests/test_abf/18425108.abf")).unwrap();
/// let channel = abf.channel(0).unwrap();
/// let sweep = channel.sweep(0).unwrap();
/// assert_eq!(sweep.len(), channel.sweep_len());
/// ```
pub struct Channel {
    storage: Arc<Storage>,
    data_offset: usize,
    channel_index: usize,
    channel_count: usize,
    file_kind: FileKind,
    sweep_len: usize,
    sweeps_count: usize,
    uom: Option<String>,
    gain: f32,
    offset: f32,
    label: Option<String>,
}

impl fmt::Debug for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Channel")
            .field("index", &self.channel_index)
            .field("label", &self.label)
            .field("uom", &self.uom)
            .field("gain", &self.gain)
            .field("offset", &self.offset)
            .field("file_kind", &self.file_kind)
            .field("sweep_len", &self.sweep_len)
            .field("sweeps_count", &self.sweeps_count)
            .finish()
    }
}

impl Channel {
    pub(crate) fn new(
        layout: ChannelLayout,
        uom: Option<String>,
        gain: f32,
        offset: f32,
        label: Option<String>,
        sweeps_count: usize,
    ) -> Self {
        let sweep_len = layout.samples_per_channel / sweeps_count.max(1);
        Self {
            storage: layout.storage,
            data_offset: layout.data_offset,
            channel_index: layout.channel_index,
            channel_count: layout.channel_count,
            file_kind: layout.file_kind,
            sweep_len,
            sweeps_count,
            uom,
            gain,
            offset,
            label,
        }
    }

    /// This channel's index within its [`crate::Abf`]'s channel list, i.e.
    /// the position [`crate::Abf::channel`]/[`crate::Abf::channels`] would
    /// return it at.
    #[must_use]
    pub fn index(&self) -> usize {
        self.channel_index
    }

    /// The channel's unit of measurement (e.g. `"pA"`, `"mV"`), or `None` if
    /// the ABF file's string table has no entry for it.
    ///
    /// Strings are decoded as Latin-1, which is what the file stores, so a
    /// micro sign comes back as `"µV"` (U+00B5). This deliberately differs
    /// from pyABF, which reports `"uV"` and drops other non-ASCII bytes.
    #[must_use]
    pub fn uom(&self) -> Option<&str> {
        self.uom.as_deref()
    }

    /// The channel's label (e.g. `"IN 0"`), or `None` if the ABF file's
    /// string table has no entry for it.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// The multiplier applied to raw [`FileKind::I16`] samples to produce
    /// physical units (see [`Channel::sweep`]). Unused for [`FileKind::F32`]
    /// channels.
    #[must_use]
    pub fn gain(&self) -> f32 {
        self.gain
    }

    /// The value added to raw [`FileKind::I16`] samples, after scaling by
    /// [`Channel::gain`], to produce physical units. Unused for
    /// [`FileKind::F32`] channels.
    #[must_use]
    pub fn offset(&self) -> f32 {
        self.offset
    }

    /// The on-disk sample representation of this channel.
    #[must_use]
    pub fn file_kind(&self) -> FileKind {
        self.file_kind
    }

    /// Distance in bytes between two consecutive samples of this channel.
    pub(crate) fn stride(&self) -> usize {
        self.channel_count
            .saturating_mul(self.file_kind.sample_width())
    }

    /// Reads `count` items spaced [`Channel::stride`] bytes apart, each
    /// `width` bytes wide, the first one `in_frame` bytes into frame `first`
    /// (frames are counted across sweeps). Calls `f(src, range)` once per
    /// chunk read: `src` starts at item `range.start`.
    ///
    /// With `in_frame` = this channel's offset and `width` = its sample
    /// width the items are its samples; with `0` and the stride they are
    /// whole frames. The range is computed with checked arithmetic, so a
    /// corrupt header cannot overflow or panic.
    pub(crate) fn for_each_chunk_of(
        &self,
        first: usize,
        count: usize,
        in_frame: usize,
        width: usize,
        mut f: impl FnMut(&[u8], Range<usize>),
    ) -> io::Result<()> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let stride = self.stride();
        let start = first
            .checked_mul(stride)
            .and_then(|b| b.checked_add(self.data_offset))
            .and_then(|b| b.checked_add(in_frame))
            .ok_or_else(invalid)?;
        let Some(last) = count.checked_sub(1) else {
            return Ok(());
        };
        let len = last
            .checked_mul(stride)
            .and_then(|b| b.checked_add(width))
            .ok_or_else(invalid)?;
        let per_chunk = (CHUNK_BYTES / stride.max(1)).max(1);
        let mut done = 0;
        let chunk_len = per_chunk.saturating_mul(stride);
        self.storage.for_each_chunk(start, len, chunk_len, |src| {
            let n = per_chunk.min(count.saturating_sub(done));
            f(src, done..done + n);
            done += n;
        })
    }

    /// Decodes this channel's samples `first..first + out.len()` (counted
    /// across sweeps) with `sample`, splitting the work across threads if
    /// `allow_par` and the `parallel` feature allow it. On error, `out` may
    /// be partly written.
    fn decode_into<T: Copy + Default + Send>(
        &self,
        first: usize,
        out: &mut [T],
        allow_par: bool,
        sample: impl Fn(&[u8]) -> T + Copy + Send + Sync,
    ) -> io::Result<()> {
        let (stride, width) = (self.stride(), self.file_kind.sample_width());
        let in_frame = self.channel_index.saturating_mul(width);
        let read = |first: usize, out: &mut [T]| {
            self.for_each_chunk_of(first, out.len(), in_frame, width, |src, range| {
                if let Some(piece) = out.get_mut(range) {
                    decode(src, stride, piece, sample);
                }
            })
        };
        if allow_par {
            crate::parallel::split_maybe_par(first, out, read)
        } else {
            read(first, out)
        }
    }

    /// Decodes samples `first..first + out.len()` in physical units.
    pub(crate) fn decode_scaled(
        &self,
        first: usize,
        out: &mut [f32],
        allow_par: bool,
    ) -> io::Result<()> {
        let (gain, offset) = (self.gain, self.offset);
        match self.file_kind {
            FileKind::I16 => self.decode_into(first, out, allow_par, move |c| {
                le_i16(c) as f32 * gain + offset
            }),
            FileKind::F32 => self.decode_into(first, out, allow_par, le_f32),
        }
    }

    /// Decodes `sweep` (already range-checked) into `out` (already exactly
    /// `sweep_len` long) in physical units. `allow_par` lets allocating
    /// callers use the `parallel` feature; allocation-free callers pass
    /// `false`.
    pub(crate) fn decode_sweep_unchecked(
        &self,
        sweep: usize,
        out: &mut [f32],
        allow_par: bool,
    ) -> io::Result<()> {
        self.decode_scaled(self.sweep_len.saturating_mul(sweep), out, allow_par)
    }

    /// `Err(SweepOutOfRange)` unless `sweep` is a valid sweep index.
    fn check_sweep(&self, sweep: usize) -> Result<(), AbfError> {
        if sweep < self.sweeps_count {
            Ok(())
        } else {
            Err(AbfError::SweepOutOfRange {
                sweep,
                sweeps_count: self.sweeps_count,
            })
        }
    }

    /// Like [`Channel::check_sweep`], and also `Err(Unsupported)` for a
    /// float32 channel, which has no int16 samples.
    fn check_raw_sweep(&self, sweep: usize) -> Result<(), AbfError> {
        self.check_sweep(sweep)?;
        if self.file_kind == FileKind::I16 {
            Ok(())
        } else {
            Err(AbfError::Unsupported(
                "raw int16 samples of a float32 channel".to_string(),
            ))
        }
    }

    /// Returns the raw, unscaled int16 samples for a sweep.
    ///
    /// Only meaningful for [`FileKind::I16`] channels. Float32 channels are
    /// already stored in physical units (see [`Channel::sweep`]), so there
    /// is no int16 representation to hand back.
    ///
    /// # Errors
    ///
    /// - [`AbfError::SweepOutOfRange`]: `sweep` is not a valid sweep index.
    /// - [`AbfError::Unsupported`]: the channel is [`FileKind::F32`].
    /// - [`AbfError::Io`]: the samples could not be read (e.g. the file was
    ///   truncated after opening).
    pub fn raw_sweep(&self, sweep: usize) -> Result<Vec<i16>, AbfError> {
        self.check_raw_sweep(sweep)?;
        let mut out = vec![0i16; self.sweep_len];
        self.decode_into(self.sweep_len.saturating_mul(sweep), &mut out, true, le_i16)?;
        Ok(out)
    }

    /// Returns the sweep in physical units.
    ///
    /// Int16 data is scaled by `gain`/`offset`; float32 data is returned as
    /// stored, since pyABF does not apply gain/offset scaling to it either.
    ///
    /// # Errors
    ///
    /// - [`AbfError::SweepOutOfRange`]: `sweep` is not a valid sweep index.
    /// - [`AbfError::Io`]: the samples could not be read (e.g. the file was
    ///   truncated after opening).
    pub fn sweep(&self, sweep: usize) -> Result<Vec<f32>, AbfError> {
        self.check_sweep(sweep)?;
        let mut out = vec![0.0f32; self.sweep_len];
        self.decode_sweep_unchecked(sweep, &mut out, true)?;
        Ok(out)
    }

    /// Decodes a sweep's samples in physical units directly into `out`,
    /// without allocating.
    ///
    /// Int16 data is scaled by `gain`/`offset`; float32 data is written as
    /// stored (see [`Channel::sweep`]).
    ///
    /// # Errors
    ///
    /// Returns `Err` without modifying `out` if:
    /// - [`AbfError::SweepOutOfRange`]: `sweep` is not a valid sweep index
    ///   for this channel.
    /// - [`AbfError::BufferLengthMismatch`]: `out`'s length does not equal
    ///   [`Channel::sweep_len`].
    ///
    /// [`AbfError::Io`] if the samples could not be read (e.g. the file was
    /// truncated after opening); `out` may then be partly written.
    ///
    /// # Examples
    ///
    /// ```
    /// use rust_abf::Abf;
    /// use std::path::Path;
    ///
    /// let abf = Abf::from_file(Path::new("tests/test_abf/18425108.abf")).unwrap();
    /// let channel = abf.channel(0).unwrap();
    /// let mut buffer = vec![0.0f32; channel.sweep_len()];
    /// channel.read_sweep_into(0, &mut buffer).unwrap();
    /// ```
    pub fn read_sweep_into(&self, sweep: usize, out: &mut [f32]) -> Result<(), AbfError> {
        self.check_sweep(sweep)?;
        if out.len() != self.sweep_len {
            return Err(AbfError::BufferLengthMismatch {
                expected: self.sweep_len,
                actual: out.len(),
            });
        }
        self.decode_sweep_unchecked(sweep, out, false)?;
        Ok(())
    }

    /// Decodes samples `start..start + out.len()` in physical units into
    /// `out`, without allocating.
    ///
    /// `start` counts samples across the whole recording, sweeps laid end to
    /// end, so the valid range is `0..sweep_len() * sweep_count`; a window
    /// may cross sweep boundaries. For a gap-free file (one sweep) this reads
    /// a time window without touching the rest of the file. Scaling is as in
    /// [`Channel::read_sweep_into`].
    ///
    /// # Errors
    ///
    /// [`AbfError::SampleOutOfRange`], without modifying `out`, if
    /// `start + out.len()` overflows or is past the last sample. A
    /// zero-length window at the very end is `Ok`.
    ///
    /// [`AbfError::Io`] if the samples could not be read (e.g. the file was
    /// truncated after opening); `out` may then be partly written.
    ///
    /// # Examples
    ///
    /// ```
    /// use rust_abf::Abf;
    /// use std::path::Path;
    ///
    /// let abf = Abf::from_file(Path::new("tests/test_abf/18425108.abf")).unwrap();
    /// let channel = abf.channel(0).unwrap();
    /// // Read 2.0 s .. 2.1 s.
    /// let rate = abf.sampling_rate() as usize;
    /// let mut window = vec![0.0f32; rate / 10];
    /// channel.read_samples_into(2 * rate, &mut window).unwrap();
    /// ```
    pub fn read_samples_into(&self, start: usize, out: &mut [f32]) -> Result<(), AbfError> {
        self.check_window(start, out.len())?;
        self.decode_scaled(start, out, false)?;
        Ok(())
    }

    /// `Err(SampleOutOfRange)` unless `start..start + len` is within this
    /// channel's samples.
    pub(crate) fn check_window(&self, start: usize, len: usize) -> Result<(), AbfError> {
        let sample_count = self.sweep_len.saturating_mul(self.sweeps_count);
        match start.checked_add(len) {
            Some(end) if end <= sample_count => Ok(()),
            _ => Err(AbfError::SampleOutOfRange {
                start,
                len,
                sample_count,
            }),
        }
    }

    /// Returns a lazy, scaled iterator over a sweep's samples in physical
    /// units.
    ///
    /// Samples are decoded 16384 at a time into a buffer the
    /// iterator owns: creating it allocates that buffer once, advancing it
    /// does not allocate. See [`Channel::sweep`] for the scaling rules.
    ///
    /// The iterator always yields exactly [`Channel::sweep_len`] items. If a
    /// block of 16384 samples cannot be read (e.g. the file was truncated
    /// after opening), each of its items is an [`AbfError::Io`] with the
    /// read error's kind; the following blocks are still tried.
    ///
    /// # Errors
    ///
    /// [`AbfError::SweepOutOfRange`]: `sweep` is not a valid sweep index.
    ///
    /// # Examples
    ///
    /// ```
    /// use rust_abf::Abf;
    /// use std::path::Path;
    ///
    /// let abf = Abf::from_file(Path::new("tests/test_abf/18425108.abf")).unwrap();
    /// let channel = abf.channel(0).unwrap();
    /// let samples: Vec<f32> = channel.sweep_iter(0).unwrap().collect::<Result<_, _>>().unwrap();
    /// assert_eq!(samples.len(), channel.sweep_len());
    /// ```
    pub fn sweep_iter(
        &self,
        sweep: usize,
    ) -> Result<impl ExactSizeIterator<Item = Result<f32, AbfError>> + '_, AbfError> {
        self.check_sweep(sweep)?;
        let first = self.sweep_len.saturating_mul(sweep);
        Ok(ChunkedIter::new(
            self,
            first,
            self.sweep_len,
            |ch, first, out| ch.decode_scaled(first, out, false),
        ))
    }

    /// Returns a lazy iterator over a sweep's raw, unscaled int16 samples.
    /// Allocates and reports unreadable samples like [`Channel::sweep_iter`].
    ///
    /// # Errors
    ///
    /// The same as [`Channel::raw_sweep`].
    pub fn raw_sweep_iter(
        &self,
        sweep: usize,
    ) -> Result<impl ExactSizeIterator<Item = Result<i16, AbfError>> + '_, AbfError> {
        self.check_raw_sweep(sweep)?;
        let first = self.sweep_len.saturating_mul(sweep);
        Ok(ChunkedIter::new(
            self,
            first,
            self.sweep_len,
            |ch, first, out| ch.decode_into(first, out, false, le_i16),
        ))
    }

    /// Returns an iterator over every sweep in physical units, in order
    /// (one item per sweep recorded in the file). See [`Channel::sweep`] for
    /// the scaling rules.
    pub fn sweeps(&self) -> impl Iterator<Item = Result<Vec<f32>, AbfError>> + '_ {
        (0..self.sweeps_count).map(|s| self.sweep(s))
    }

    /// The number of samples in one sweep of this channel.
    #[must_use]
    pub fn sweep_len(&self) -> usize {
        self.sweep_len
    }
}

/// Samples decoded per refill by [`ChunkedIter`].
const ITER_CHUNK: usize = 16 * 1024;

/// Iterator over `len` samples of a channel starting at sample `first`
/// (counted across sweeps), decoded [`ITER_CHUNK`] at a time by `fill`.
/// Every item of a block `fill` failed on is an `Err` with that error's kind.
struct ChunkedIter<'a, T> {
    channel: &'a Channel,
    next: usize,
    end: usize,
    buf: Vec<T>,
    pos: usize,
    /// Kind of the error the last failed block hit, and how many of its
    /// items are still to be yielded as `Err`.
    failed: io::ErrorKind,
    failed_left: usize,
    fill: Fill<T>,
}

type Fill<T> = fn(&Channel, usize, &mut [T]) -> io::Result<()>;

impl<'a, T: Copy + Default> ChunkedIter<'a, T> {
    fn new(channel: &'a Channel, first: usize, len: usize, fill: Fill<T>) -> Self {
        Self {
            channel,
            next: first,
            end: first.saturating_add(len),
            buf: Vec::with_capacity(ITER_CHUNK.min(len)),
            pos: 0,
            failed: io::ErrorKind::Other,
            failed_left: 0,
            fill,
        }
    }

    /// Yields the next `Err` of a failed block, or refills `buf` with the
    /// next block and yields its first item.
    #[cold]
    fn next_slow(&mut self) -> Option<Result<T, AbfError>> {
        if self.failed_left == 0 {
            let n = ITER_CHUNK.min(self.end - self.next);
            if n == 0 {
                return None;
            }
            self.buf.resize(n, T::default());
            self.pos = 0;
            if let Err(e) = (self.fill)(self.channel, self.next, &mut self.buf) {
                self.buf.clear();
                self.failed = e.kind();
                self.failed_left = n;
            }
            self.next += n;
        }
        if self.failed_left > 0 {
            self.failed_left -= 1;
            return Some(Err(AbfError::Io(self.failed.into())));
        }
        let item = self.buf.get(self.pos).copied();
        self.pos += 1;
        item.map(Ok)
    }
}

impl<T: Copy + Default> Iterator for ChunkedIter<'_, T> {
    type Item = Result<T, AbfError>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(&x) = self.buf.get(self.pos) {
            self.pos += 1;
            return Some(Ok(x));
        }
        self.next_slow()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.buf.len() - self.pos + self.failed_left + (self.end - self.next);
        (left, Some(left))
    }
}

impl<T: Copy + Default> ExactSizeIterator for ChunkedIter<'_, T> {}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
pub(crate) mod test_support {
    use super::*;
    use std::io::Write;

    /// Builds a single-channel `Channel` backed by a real
    /// temporary file, so unit tests exercise the same lazy decode path as
    /// production code instead of a synthetic in-memory shortcut.
    fn build_channel(
        bytes: &[u8],
        file_kind: FileKind,
        sweeps_count: usize,
    ) -> (tempfile::NamedTempFile, Channel) {
        let mut file = tempfile::NamedTempFile::new().expect("create temp file");
        file.write_all(bytes).expect("write temp file");
        file.flush().expect("flush temp file");
        let file_storage = Storage::open(file.reopen().unwrap()).unwrap();
        let storage = Arc::new(file_storage);
        let samples_per_channel = bytes.len() / file_kind.sample_width();
        let layout = ChannelLayout {
            storage,
            data_offset: 0,
            channel_index: 0,
            channel_count: 1,
            samples_per_channel,
            file_kind,
        };
        let channel = Channel::new(
            layout,
            Some("test".to_string()),
            1.0,
            0.0,
            Some("test".to_string()),
            sweeps_count,
        );
        (file, channel)
    }

    pub(crate) fn i16_channel(
        values: &[i16],
        sweeps_count: usize,
    ) -> (tempfile::NamedTempFile, Channel) {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        build_channel(&bytes, FileKind::I16, sweeps_count)
    }

    pub(crate) fn f32_channel(
        values: &[f32],
        sweeps_count: usize,
    ) -> (tempfile::NamedTempFile, Channel) {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        build_channel(&bytes, FileKind::F32, sweeps_count)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn make_channel(values: Vec<i16>, sweeps_count: usize) -> Channel {
        test_support::i16_channel(&values, sweeps_count).1
    }

    fn make_f32_channel(values: Vec<f32>, sweeps_count: usize) -> Channel {
        test_support::f32_channel(&values, sweeps_count).1
    }

    #[test]
    fn get_raw_sweep_returns_none_at_sweeps_count_boundary() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        assert!(ch.raw_sweep(3).is_err());
        assert!(ch.raw_sweep(usize::MAX).is_err());
    }

    #[test]
    fn get_raw_sweep_returns_exact_sweep_len_for_last_sweep() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        let last = ch.raw_sweep(2).unwrap();
        assert_eq!(last.len(), ch.sweep_len());
        assert_eq!(last, vec![4, 5]);
    }

    #[test]
    fn get_raw_sweep_does_not_absorb_remainder_into_last_sweep() {
        // 7 values over 3 sweeps: sweep_len = 7 / 3 = 2 (integer division), so
        // every sweep must be exactly 2 points long and the trailing value
        // that doesn't fit evenly is excluded rather than tacked onto the
        // last sweep.
        let ch = make_channel(vec![10, 20, 30, 40, 50, 60, 70], 3);
        assert_eq!(ch.sweep_len(), 2);
        for s in 0..3 {
            assert_eq!(ch.raw_sweep(s).unwrap().len(), 2);
        }
        assert_eq!(ch.raw_sweep(2).unwrap(), vec![50, 60]);
    }

    #[test]
    fn get_file_kind_reflects_the_stored_representation() {
        assert_eq!(make_channel(vec![0], 1).file_kind(), FileKind::I16);
        assert_eq!(make_f32_channel(vec![0.0], 1).file_kind(), FileKind::F32);
    }

    #[test]
    fn f32_channel_raw_sweep_is_unsupported() {
        let ch = make_f32_channel(vec![1.5, -2.25, 3.0, 4.0], 2);
        assert!(matches!(ch.raw_sweep(0), Err(AbfError::Unsupported(_))));
        assert!(matches!(ch.raw_sweep(1), Err(AbfError::Unsupported(_))));
    }

    #[test]
    fn f32_channel_get_sweep_returns_values_unscaled() {
        let mut ch = make_f32_channel(vec![1.5, -2.25, 3.0, 4.0], 2);
        // gain/offset must be ignored for float data even if non-default.
        ch.gain = 2.0;
        ch.offset = 100.0;
        assert_eq!(ch.sweep(0).unwrap(), vec![1.5, -2.25]);
        assert_eq!(ch.sweep(1).unwrap(), vec![3.0, 4.0]);
    }

    #[test]
    fn f32_channel_get_sweep_returns_none_out_of_range() {
        let ch = make_f32_channel(vec![1.5, -2.25], 1);
        assert!(ch.sweep(1).is_err());
    }

    #[test]
    fn i16_channel_get_sweep_applies_gain_and_offset() {
        let mut ch = make_channel(vec![1, 2, 3, 4], 2);
        ch.gain = 2.0;
        ch.offset = 1.0;
        assert_eq!(ch.sweep(0).unwrap(), vec![3.0, 5.0]);
        assert_eq!(ch.sweep(1).unwrap(), vec![7.0, 9.0]);
    }

    #[test]
    fn read_sweep_into_returns_err_on_sweep_out_of_range() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        let mut out = [0.0f32; 2];
        assert!(matches!(
            ch.read_sweep_into(3, &mut out),
            Err(AbfError::SweepOutOfRange {
                sweep: 3,
                sweeps_count: 3
            })
        ));
    }

    #[test]
    fn read_sweep_into_returns_err_on_wrong_buffer_length() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        let mut too_short = [0.0f32; 1];
        assert!(matches!(
            ch.read_sweep_into(0, &mut too_short),
            Err(AbfError::BufferLengthMismatch {
                expected: 2,
                actual: 1
            })
        ));
        let mut too_long = [0.0f32; 3];
        assert!(matches!(
            ch.read_sweep_into(0, &mut too_long),
            Err(AbfError::BufferLengthMismatch {
                expected: 2,
                actual: 3
            })
        ));
    }

    #[test]
    fn read_sweep_into_fills_buffer_with_scaled_i16_values() {
        let mut ch = make_channel(vec![1, 2, 3, 4], 2);
        ch.gain = 2.0;
        ch.offset = 1.0;
        let mut out = [0.0f32; 2];
        ch.read_sweep_into(0, &mut out).unwrap();
        assert_eq!(out, [3.0, 5.0]);
        ch.read_sweep_into(1, &mut out).unwrap();
        assert_eq!(out, [7.0, 9.0]);
    }

    #[test]
    fn read_sweep_into_fills_buffer_with_unscaled_f32_values() {
        let mut ch = make_f32_channel(vec![1.5, -2.25, 3.0, 4.0], 2);
        ch.gain = 2.0;
        ch.offset = 100.0;
        let mut out = [0.0f32; 2];
        ch.read_sweep_into(0, &mut out).unwrap();
        assert_eq!(out, [1.5, -2.25]);
        ch.read_sweep_into(1, &mut out).unwrap();
        assert_eq!(out, [3.0, 4.0]);
    }

    #[test]
    fn sweep_iter_returns_none_out_of_range() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        assert!(ch.sweep_iter(3).is_err());
        assert!(ch.sweep_iter(usize::MAX).is_err());
    }

    #[test]
    fn sweep_iter_yields_scaled_values_and_reports_exact_len() {
        let mut ch = make_channel(vec![1, 2, 3, 4], 2);
        ch.gain = 2.0;
        ch.offset = 1.0;
        let iter = ch.sweep_iter(1).unwrap();
        assert_eq!(iter.len(), 2);
        assert_eq!(iter.collect::<Result<Vec<_>, _>>().unwrap(), vec![7.0, 9.0]);
    }

    #[test]
    fn raw_sweep_iter_is_unsupported_for_f32_channel() {
        let ch = make_f32_channel(vec![1.5, -2.25], 1);
        assert!(matches!(
            ch.raw_sweep_iter(0),
            Err(AbfError::Unsupported(_))
        ));
    }

    #[test]
    fn raw_sweep_iter_returns_none_out_of_range() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        assert!(ch.raw_sweep_iter(3).is_err());
    }

    #[test]
    fn raw_sweep_iter_yields_raw_values_and_reports_exact_len() {
        let ch = make_channel(vec![0, 1, 2, 3, 4, 5], 3);
        let iter = ch.raw_sweep_iter(2).unwrap();
        assert_eq!(iter.len(), 2);
        assert_eq!(iter.collect::<Result<Vec<_>, _>>().unwrap(), vec![4, 5]);
    }

    #[test]
    fn index_reflects_position_in_the_channel_layout() {
        let (_file, ch1) = test_support::i16_channel(&[1, 2, 3], 1);
        assert_eq!(ch1.index(), 0);
    }

    #[test]
    fn uom_and_label_are_none_when_not_provided() {
        let layout_channel = {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            {
                use std::io::Write;
                file.write_all(&[0, 0]).unwrap();
                file.flush().unwrap();
            }
            let file_storage = Storage::open(file.reopen().unwrap()).unwrap();
            let storage = Arc::new(file_storage);
            let channel = Channel::new(
                ChannelLayout {
                    storage,
                    data_offset: 0,
                    channel_index: 0,
                    channel_count: 1,
                    samples_per_channel: 1,
                    file_kind: FileKind::I16,
                },
                None,
                1.0,
                0.0,
                None,
                1,
            );
            (file, channel)
        };
        let (_file, ch) = layout_channel;
        assert_eq!(ch.uom(), None);
        assert_eq!(ch.label(), None);
    }

    #[test]
    fn multi_channel_layout_deinterleaves_by_stride() {
        // interleaved as ch0, ch1, ch0, ch1, ch0, ch1
        let values: [i16; 6] = [1, -1, 2, -2, 3, -3];
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        {
            use std::io::Write;
            file.write_all(&bytes).unwrap();
            file.flush().unwrap();
        }
        let file_storage = Storage::open(file.reopen().unwrap()).unwrap();
        let storage = Arc::new(file_storage);

        let ch0 = Channel::new(
            ChannelLayout {
                storage: storage.clone(),
                data_offset: 0,
                channel_index: 0,
                channel_count: 2,
                samples_per_channel: 3,
                file_kind: FileKind::I16,
            },
            Some("test".to_string()),
            1.0,
            0.0,
            Some("ch0".to_string()),
            1,
        );
        let ch1 = Channel::new(
            ChannelLayout {
                storage,
                data_offset: 0,
                channel_index: 1,
                channel_count: 2,
                samples_per_channel: 3,
                file_kind: FileKind::I16,
            },
            Some("test".to_string()),
            1.0,
            0.0,
            Some("ch1".to_string()),
            1,
        );
        assert_eq!(ch0.raw_sweep(0).unwrap(), vec![1, 2, 3]);
        assert_eq!(ch1.raw_sweep(0).unwrap(), vec![-1, -2, -3]);
        assert_eq!(ch0.index(), 0);
        assert_eq!(ch1.index(), 1);
    }

    // ---- multi-channel / runtime-stride / truncation / overflow ----

    fn owned_storage(bytes: Vec<u8>) -> Arc<Storage> {
        Arc::new(Storage::Owned(Arc::from(bytes)))
    }

    fn layout(
        storage: &Arc<Storage>,
        data_offset: usize,
        channel_index: usize,
        channel_count: usize,
        samples_per_channel: usize,
        file_kind: FileKind,
    ) -> ChannelLayout {
        ChannelLayout {
            storage: storage.clone(),
            data_offset,
            channel_index,
            channel_count,
            samples_per_channel,
            file_kind,
        }
    }

    fn i16_bytes(values: &[i16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn f32_bytes(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn three_channel_i16_runtime_stride_deinterleaves_every_api() {
        // 3 channels, 2 sweeps of 5 samples: 30 interleaved values.
        let per_channel = |c: usize| -> Vec<i16> {
            (0..10)
                .map(|j| (c as i16 + 1) * 100 + j as i16 - 4)
                .collect()
        };
        let mut values = Vec::new();
        for j in 0..10 {
            for c in 0..3 {
                values.push(per_channel(c)[j]);
            }
        }
        let storage = owned_storage(i16_bytes(&values));
        for c in 0..3usize {
            let (gain, offset) = (0.5 + c as f32, -1.25 * (c as f32 + 1.0));
            let ch = Channel::new(
                layout(&storage, 0, c, 3, 10, FileKind::I16),
                None,
                gain,
                offset,
                None,
                2,
            );
            assert_eq!(ch.stride(), 6);
            assert_eq!(ch.sweep_len(), 5);
            let expected_raw = per_channel(c);
            for s in 0..2 {
                let raw = &expected_raw[s * 5..(s + 1) * 5];
                let scaled: Vec<f32> = raw.iter().map(|&v| v as f32 * gain + offset).collect();
                assert_eq!(ch.raw_sweep(s).unwrap(), raw);
                assert_eq!(ch.sweep(s).unwrap(), scaled);
                let mut buf = [f32::NAN; 5];
                ch.read_sweep_into(s, &mut buf).unwrap();
                assert_eq!(buf.to_vec(), scaled);
                let it = ch.sweep_iter(s).unwrap();
                assert_eq!(it.len(), 5);
                assert_eq!(it.collect::<Result<Vec<_>, _>>().unwrap(), scaled);
                let it = ch.raw_sweep_iter(s).unwrap();
                assert_eq!(it.len(), 5);
                assert_eq!(it.collect::<Result<Vec<_>, _>>().unwrap(), raw);
            }
        }
    }

    #[test]
    fn three_channel_f32_stride_12_deinterleaves_every_api() {
        let per_channel =
            |c: usize| -> Vec<f32> { (0..6).map(|j| (c as f32 + 1.0) * 10.5 - j as f32).collect() };
        let mut values = Vec::new();
        for j in 0..6 {
            for c in 0..3 {
                values.push(per_channel(c)[j]);
            }
        }
        let storage = owned_storage(f32_bytes(&values));
        for c in 0..3usize {
            // gain/offset must be ignored for float data.
            let ch = Channel::new(
                layout(&storage, 0, c, 3, 6, FileKind::F32),
                None,
                3.0,
                99.0,
                None,
                2,
            );
            assert_eq!(ch.stride(), 12);
            let exp = per_channel(c);
            for s in 0..2 {
                let want = &exp[s * 3..(s + 1) * 3];
                assert!(ch.raw_sweep(s).is_err());
                assert!(ch.raw_sweep_iter(s).is_err());
                assert_eq!(ch.sweep(s).unwrap(), want);
                let mut buf = [f32::NAN; 3];
                ch.read_sweep_into(s, &mut buf).unwrap();
                assert_eq!(buf, *want);
                let it = ch.sweep_iter(s).unwrap();
                assert_eq!(it.len(), 3);
                assert_eq!(it.collect::<Result<Vec<_>, _>>().unwrap(), want);
            }
        }
    }

    #[test]
    fn data_offset_and_channel_index_are_honoured() {
        // 3 junk bytes, then 2 channels interleaved.
        let mut bytes = vec![0xAA, 0xBB, 0xCC];
        bytes.extend(i16_bytes(&[1, -1, 2, -2, 3, -3]));
        let storage = owned_storage(bytes);
        let ch1 = Channel::new(
            layout(&storage, 3, 1, 2, 3, FileKind::I16),
            None,
            1.0,
            0.0,
            None,
            1,
        );
        assert_eq!(ch1.raw_sweep(0).unwrap(), vec![-1, -2, -3]);
    }

    /// The kind of an `Err(AbfError::Io)`, `None` for anything else.
    fn io_kind<T>(r: &Result<T, AbfError>) -> Option<io::ErrorKind> {
        match r {
            Err(AbfError::Io(e)) => Some(e.kind()),
            _ => None,
        }
    }

    #[test]
    fn truncated_data_is_an_error_for_the_incomplete_sweep() {
        // Claims 2 sweeps x 4 samples, but the bytes stop one byte short of
        // covering sweep 1's last sample.
        let mut bytes = i16_bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
        bytes.pop();
        let storage = owned_storage(bytes);
        let ch = Channel::new(
            layout(&storage, 0, 0, 1, 8, FileKind::I16),
            None,
            2.0,
            1.0,
            None,
            2,
        );
        assert_eq!(ch.sweep_len(), 4);
        assert_eq!(ch.raw_sweep(0).unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(ch.sweep(0).unwrap(), vec![3.0, 5.0, 7.0, 9.0]);

        let eof = Some(io::ErrorKind::UnexpectedEof);
        assert_eq!(io_kind(&ch.sweep(1)), eof);
        assert_eq!(io_kind(&ch.raw_sweep(1)), eof);
        let mut buf = [7.0f32; 4];
        assert_eq!(io_kind(&ch.read_sweep_into(1, &mut buf)), eof);
        assert_eq!(io_kind(&ch.read_samples_into(4, &mut buf)), eof);
        assert!(ch.read_samples_into(2, &mut buf).is_ok());
        // Iterators keep their exact length: one `Err` per unreadable sample.
        let items: Vec<_> = ch.sweep_iter(1).unwrap().collect();
        assert_eq!(items.len(), 4);
        assert!(items.iter().all(|r| io_kind(r) == eof));
        let items: Vec<_> = ch.raw_sweep_iter(1).unwrap().collect();
        assert_eq!(items.len(), 4);
        assert!(items.iter().all(|r| io_kind(r) == eof));
    }

    #[test]
    fn sweep_iter_reports_errors_only_for_the_unreadable_block() {
        let n = ITER_CHUNK + 10;
        let values: Vec<i16> = (0..n).map(|i| (i % 1000) as i16).collect();
        let mut bytes = i16_bytes(&values);
        bytes.pop();
        let storage = owned_storage(bytes);
        let ch = Channel::new(
            layout(&storage, 0, 0, 1, n, FileKind::I16),
            None,
            1.0,
            0.0,
            None,
            1,
        );
        let items: Vec<_> = ch.sweep_iter(0).unwrap().collect();
        assert_eq!(items.len(), n);
        for (i, item) in items.iter().enumerate() {
            if i < ITER_CHUNK {
                assert_eq!(item.as_ref().unwrap(), &f32::from(values[i]), "{i}");
            } else {
                assert_eq!(io_kind(item), Some(io::ErrorKind::UnexpectedEof), "{i}");
            }
        }
    }

    #[test]
    fn truncated_multi_channel_f32_is_an_error() {
        // 2 channels, 1 sweep of 3 frames claimed, only 2 frames present.
        let storage = owned_storage(f32_bytes(&[1.0, -1.0, 2.0, -2.0]));
        for c in 0..2 {
            let ch = Channel::new(
                layout(&storage, 0, c, 2, 3, FileKind::F32),
                None,
                1.0,
                0.0,
                None,
                1,
            );
            assert!(io_kind(&ch.sweep(0)).is_some());
            let mut buf = [5.0f32; 3];
            assert!(io_kind(&ch.read_sweep_into(0, &mut buf)).is_some());
            let items: Vec<_> = ch.sweep_iter(0).unwrap().collect();
            assert_eq!(items.len(), 3);
            assert!(items.iter().all(|r| io_kind(r).is_some()));
        }
    }

    #[test]
    fn huge_data_offset_is_an_error_not_an_overflow_or_panic() {
        let storage = owned_storage(i16_bytes(&[1, 2, 3, 4]));
        let ch = Channel::new(
            layout(&storage, usize::MAX - 1, 0, 1, 4, FileKind::I16),
            None,
            1.0,
            0.0,
            None,
            1,
        );
        let mut buf = [9.0f32; 4];
        assert!(io_kind(&ch.read_sweep_into(0, &mut buf)).is_some());
        let items: Vec<_> = ch.sweep_iter(0).unwrap().collect();
        assert_eq!(items.len(), 4);
        assert!(items.iter().all(|r| io_kind(r).is_some()));
        assert!(io_kind(&ch.raw_sweep(0)).is_some());
        assert!(ch.raw_sweep_iter(0).unwrap().all(|r| io_kind(&r).is_some()));
    }

    #[test]
    fn huge_channel_count_is_an_error_not_an_overflow_or_panic() {
        let storage = owned_storage(i16_bytes(&[1, 2, 3, 4]));
        for (kind, index) in [(FileKind::I16, 1), (FileKind::F32, usize::MAX / 2 - 1)] {
            let ch = Channel::new(
                layout(&storage, 0, index, usize::MAX / 2, 4, kind),
                None,
                1.0,
                0.0,
                None,
                2,
            );
            for s in 0..2 {
                let mut buf = [9.0f32; 2];
                assert!(io_kind(&ch.read_sweep_into(s, &mut buf)).is_some());
                let items: Vec<_> = ch.sweep_iter(s).unwrap().collect();
                assert_eq!(items.len(), 2);
                assert!(items.iter().all(|r| io_kind(r).is_some()));
            }
        }
    }
}
