# Benchmarks

Baseline numbers for `rust_abf` 0.4.4, established as part of [F3]. Re-run with
`cargo bench` (timing, via [Criterion](https://github.com/bheisler/criterion.rs)) and
`cargo test --test memory -- --nocapture` (peak memory) whenever a `src/` data path
changes, and compare against these numbers — see the performance guard in `CLAUDE.md`
(no regressions greater than 5% without justification).

Only the two ABF2 fixtures are exercised. `05210017_vc_abf1.abf` is an ABF1 file and
`Abf::from_file` does not support ABF1 yet ([20]): it returns
`Err(AbfError::UnsupportedVersion(_))`.

Plain `cargo bench` also runs the storage benchmarks below on a 64 MB synthetic file,
which adds a few minutes. To compare against the fixture numbers in this file,
`cargo bench --bench read` is enough.

## Storage-backend benchmarks ([34])

`benches/storage.rs` (timing) and `benches/storage_memory.rs` (peak resident memory)
compare how a file is opened (`from_file` vs `from_bytes`, and pread in [21]) on large
files, in warm and cold cache, across access patterns. **Reference numbers come from the
maintainer's Windows PC with real recordings**; `bench.yml` (manual trigger) runs them on
Linux.

### Running on Windows with your own recordings

```powershell
# Real files: a ;-separated list. Synthetic files are generated once into target\bench-data.
$env:RUST_ABF_BENCH_FILES = "D:\recordings\long_gapfree.abf;D:\recordings\episodic.abf"
$env:RUST_ABF_BENCH_SYNTH_MB = "1024"        # "" for none; e.g. "1024,6144"
$env:RUST_ABF_BENCH_CACHE = "warm,cold"
cargo bench --bench storage                  # Criterion output in target\criterion
cargo bench --bench storage_memory           # table: target\bench-results\storage_memory.md
```

On Linux, use `export` and `:` as the separator. Optional knobs:
- `RUST_ABF_BENCH_OWNED_MAX_MB` (default 2048): skip `from_bytes` for bigger files, because
  it loads the whole file.
- `RUST_ABF_BENCH_BUF_MAX_MB` (default 512): skip `read_all_into` when one sweep's `f32`
  buffers are bigger. That happens with a long gap-free file, which is a single sweep;
  windowed reads arrive with [27].

Criterion filters work as usual, e.g. `cargo bench --bench storage -- stream_all`.

The cases (`open`, `first_second`, `stream_all`, `read_all_into`, `random_sweeps`) are
documented on `Case` in `benches/common/mod.rs`. Every iteration opens the file, so
`cold` measures a real first access.

How caches are dropped, without admin rights:
- **Cold on Windows:** before each iteration, the file is opened and closed with
  `FILE_FLAG_NO_BUFFERING`, which purges its cached pages. Checked on a 2 GB file: ~310 ms
  warm vs ~600 ms after eviction.
- **Cold on Linux:** `posix_fadvise(POSIX_FADV_DONTNEED)`.
- **Memory:** each case runs once in a fresh child process that samples its resident
  memory (RSS / working set) every 1 ms. Mapped file pages count, unlike in
  `tests/memory.rs`.

Under `cargo test --all-targets`, both benches run in smoke mode: a 1 MB synthetic file,
warm and cold, and no result files written. This is the CI smoke check (`ci.yml`).

### Results

Maintainer's PC: Intel i7-12700K, 32 GB RAM, SK hynix PC801 1 TB NVMe, Windows 11.
Files: two real gap-free recordings (2 channels, int16, 1.25 MHz; 1.9 GB and 1.5 GB) and
1 GiB synthetic gap-free and episodic files (`RUST_ABF_BENCH_SYNTH_MB=1024`). Criterion
means for `from_file`, mmap (0.6.0, commit `94aeee8`) vs positional reads ([21]):

| file | case | mmap warm | pread warm | mmap cold | pread cold |
| --- | --- | ---: | ---: | ---: | ---: |
| real 1.9 GB | `open` | 66.8 µs | 24.0 µs | 236 µs | 551 µs |
| real 1.9 GB | `first_second` | 3.68 ms | 4.91 ms | 6.04 ms | 6.96 ms |
| real 1.9 GB | `stream_all` | 1.43 s | 1.48 s | 2.00 s | 1.79 s |
| real 1.5 GB | `open` | 60.5 µs | 34.5 µs | 258 µs | 503 µs |
| real 1.5 GB | `first_second` | 3.59 ms | 6.60 ms | 5.67 ms | 7.75 ms |
| real 1.5 GB | `stream_all` | 1.14 s | 1.22 s | 1.59 s | 1.44 s |
| synth gap-free 1 GiB | `stream_all` | 763 ms | 1.03 s | 1.79 s | 1.15 s |
| synth episodic 1 GiB | `stream_all` | 744 ms | 1.05 s | 1.06 s | 1.21 s |
| synth episodic 1 GiB | `read_all_into` | 774 ms | 712 ms | 1.56 s | 1.25 s |
| synth episodic 1 GiB | `random_sweeps` | 5.70 ms | 2.87 ms | 24.2 ms | 13.7 ms |

Peak resident memory (`storage_memory`), `from_file`:

| file | case | mmap | pread |
| --- | --- | ---: | ---: |
| real 1.9 GB | `stream_all` | 1904 MB | 4.4 MB |
| real 1.5 GB | `stream_all` | 1543 MB | 4.5 MB |
| synth episodic 1 GiB | `read_all_into` | 1028 MB | 4.6 MB |
| synth episodic 1 GiB | `random_sweeps` | 10.2 MB | 4.6 MB |
| any | `open` | 4.1–4.2 MB | 4.1 MB |

`from_bytes` is unchanged by [21]: it peaks at about twice the file size (the `Vec` is
copied into an `Arc<[u8]>`). Since [35] it keeps the caller's `Vec` without copying, so its
peak is the file size itself.

## Machine

- CI runner equivalent (GitHub Actions `ubuntu-latest`-class VM): x86_64, 4 vCPUs, 15 GiB RAM
- OS: Ubuntu 24.04 (noble), kernel 6.17
- `cargo 1.98.1 (797e8a9bc 2026-08-05)`, release profile (`cargo bench` default)

## Before / after [7] (lazy, mmap-backed data access)

[7] replaced `from_abf_v2`'s eager copy-and-de-interleave of the whole data
section into `Vec<i16>`/`Vec<f32>` buffers with lazy, per-sweep decoding
straight out of the memory-mapped file (`Channel` now holds an `Arc<Storage>`,
a data offset, and a stride, and computes each sample's byte offset on
demand). This is a direct trade: `open` no longer touches the sample data at
all (so it's ~1000x faster and allocates a constant, small amount regardless
of file size), but every sweep read now decodes straight from interleaved,
non-contiguous mmap bytes instead of copying a pre-deinterleaved contiguous
buffer, so per-read time regresses. This is the trade-off the issue asks
for, not an accident: `CLAUDE.md` ranks "low memory" above "speed" in the
project's goals, and this issue is specifically about the low-memory goal —
opening a large file should no longer require enough free memory to hold a
full decoded copy of it.

### Timing (`cargo bench`, `benches/read.rs`)

Criterion reports `[lower bound, estimate, upper bound]` of the mean.

| Benchmark | Fixture | Before (0.4.4) | After ([7]) | Change |
| --- | --- | --- | --- | --- |
| `open` | `14o08011_ic_pair.abf` (7.2 MB) | 23.75 ms | 17.26 µs | ~1376x faster |
| `open` | `18425108.abf` (1.0 MB) | 2.73 ms | 16.51 µs | ~165x faster |
| `read_all_sweeps_f32` | `14o08011_ic_pair.abf` | 1.083 ms | 2.718 ms | ~2.5x slower |
| `read_all_sweeps_f32` | `18425108.abf` | 205.9 µs | 397.6 µs | ~1.9x slower |
| `read_all_sweeps_raw` | `14o08011_ic_pair.abf` | 270.0 µs | 2.580 ms | ~9.6x slower |
| `read_all_sweeps_raw` | `18425108.abf` | 66.8 µs | 377.9 µs | ~5.7x slower |

`open` now only memory-maps the file and parses the (small, fixed-size)
header/section metadata, independent of the data section's size — hence the
roughly constant, sub-20µs time for both fixtures instead of scaling with
file size. `read_all_sweeps_raw` regresses more than `read_all_sweeps_f32`
because its *old* implementation was effectively a contiguous slice copy
(`slice.par_iter().copied().collect()`), the cheapest possible operation;
its new implementation, like `read_all_sweeps_f32`, must compute a strided
byte offset and bounds-checked slice per sample, which also defeats
sequential-access prefetching on the interleaved mmap bytes. Every
`Abf::from_file` call in a full read-then-discard workload still comes out
far ahead: e.g. for `14o08011_ic_pair.abf`, old `open` + `read_all_sweeps_f32`
totalled ~24.8 ms, new totals ~2.74 ms.

### Peak memory (`cargo test --release --test memory -- --nocapture --test-threads=1`, `tests/memory.rs`)

Measured with a custom counting `#[global_allocator]` (`tests/common/alloc_counter.rs`)
in a dedicated test binary; "peak bytes" is the highest total bytes-allocated
watermark reached while the measured closure ran. `--test-threads=1` avoids the
two tests' allocation counts bleeding into each other (the allocator is a single
process-wide counter); the in-binary tests instead serialize via a `Mutex`.

| Fixture | `Abf::from_file` peak (before) | `Abf::from_file` peak (after) | Read one sweep peak (before) | Read one sweep peak (after) |
| --- | --- | --- | --- | --- |
| `14o08011_ic_pair.abf` | 11,442,218 bytes (~10.9 MiB) | 15,791 bytes (~15.4 KiB) | 10,838,070 bytes (~10.3 MiB) | 2,447,456 bytes (~2.3 MiB) |
| `18425108.abf` | 1,577,370 bytes (~1.5 MiB) | 49,253 bytes (~48.1 KiB) | 2,538,064 bytes (~2.4 MiB) | 1,047,450 bytes (~1.0 MiB) |

`Abf::from_file` peak memory dropped from ~1.5-1.6x the raw file size to a small,
file-size-independent amount (header/section metadata plus a handful of small
`String`/`Vec` allocations) — both fixtures now open under the 64 KiB budget
asserted by `tests/memory.rs`'s `opening_a_file_does_not_copy_sample_data_onto_the_heap`
test. Reading one sweep also dropped, since decoding no longer needs the
whole pre-deinterleaved dataset resident to begin with.

## Before / after [8] (allocation-free sweep reading API)

[8] adds `Channel::read_sweep_into` (decode a sweep directly into a
caller-supplied `&mut [f32]`), and `Channel::sweep_iter`/`raw_sweep_iter`
(lazy, per-sample iterators), so a tight loop over many sweeps can reuse one
buffer instead of allocating a fresh `Vec` per call. `get_sweep`/`get_raw_sweep`
are reimplemented on top of these instead of keeping their own separate
decode path.

This required dropping the `rayon`-parallel decode that `get_sweep`/
`get_raw_sweep` used internally (and removing the now-unused `rayon`
dependency): `read_sweep_into` must be *provably* allocation-free, but
rayon's global thread pool allocates on its first use per process and can
grow its per-worker deques on subsequent parallel calls, so calling into it
from `read_sweep_into` would make the zero-allocation guarantee this issue
asks for either false or dependent on unstable rayon internals. All three
new APIs, and `get_sweep`/`get_raw_sweep` built on top of them, now decode
sequentially. `CLAUDE.md` ranks "low memory" above "speed", and this issue
is specifically about the low-memory goal, so this trade (like [7]'s) is
accepted rather than avoided.

### Timing (`cargo bench`, `benches/read.rs`)

| Benchmark | Fixture | Before ([7]) | After ([8]) | Change |
| --- | --- | --- | --- | --- |
| `open` | `14o08011_ic_pair.abf` | 21.57 µs | 21.68 µs | ~1% slower (noise) |
| `open` | `18425108.abf` | 20.04 µs | 20.98 µs | ~5% slower (noise) |
| `read_all_sweeps_f32` | `14o08011_ic_pair.abf` | 3.206 ms | 3.679 ms | ~15% slower |
| `read_all_sweeps_f32` | `18425108.abf` | 480.2 µs | 509.5 µs | ~6% slower |
| `read_all_sweeps_raw` | `14o08011_ic_pair.abf` | 3.333 ms | 4.954 ms | ~49% slower |
| `read_all_sweeps_raw` | `18425108.abf` | 489.3 µs | 689.7 µs | ~41% slower |
| `read_all_sweeps_into` (new) | `14o08011_ic_pair.abf` | n/a | 3.504 ms | n/a |
| `read_all_sweeps_into` (new) | `18425108.abf` | n/a | 511.5 µs | n/a |

`open` is unaffected (it never touched sample decoding). `read_all_sweeps_raw`
regresses the most, same as in [7]'s table, because it lost the most from
giving up parallelism: `get_raw_sweep`'s old body was `range.into_par_iter()
.map(read_i16).collect()`, now it's `raw_sweep_iter(..).collect()`, a plain
sequential loop. `read_all_sweeps_into` (the new, allocation-free entry
point) lands close to `read_all_sweeps_f32`, as expected since `get_sweep`
now just allocates a `Vec` and calls the same `read_sweep_into` body.

### Peak memory (`cargo test --release --test memory -- --nocapture --test-threads=1`, `tests/memory.rs`)

| Fixture | Read one sweep peak (before [8]) | Read one sweep peak (after [8]) | `read_sweep_into` over every sweep/channel, reused buffer |
| --- | --- | --- | --- |
| `14o08011_ic_pair.abf` | 2,447,456 bytes | 2,414,296 bytes | 0 bytes beyond the buffer |
| `18425108.abf` | 1,047,450 bytes | 1,014,290 bytes | 0 bytes beyond the buffer |

Dropping rayon also shaved a few KiB off `get_sweep`'s own peak (no more
per-call thread-pool/work-splitting bookkeeping). The new
`read_sweep_into_does_not_allocate_after_the_buffer_is_reused` test in
`tests/memory.rs` asserts the last column directly: reading every sweep of
every channel through one reused buffer allocates no more than the buffer
itself did.

## Before / after [9] (remove `byteorder`, confirm `rayon` already gone)

[9] found that `rayon` had already been fully removed from `src/` as part of
[8] (see above) and was not a `Cargo.toml` dependency to begin with, so the
only remaining work was replacing `byteorder`'s `ReadBytesExt` calls in
`src/byte_reader.rs` with `u16/i16/u32/i32/f32::from_le_bytes`. `ByteReader`
is only used for header/section parsing, not per-sample decoding (`Channel`'s
sweep decode already used `from_le_bytes` directly, see `channel.rs`), so no
timing change on the hot data path is expected. `cargo tree -e normal` now
shows only `memmap2` (and its own `libc` dependency) as normal dependencies.

### Timing (`cargo bench`, `benches/read.rs`)

| Benchmark | Fixture | Before [9] (= after [8]) | After [9] | Change |
| --- | --- | --- | --- | --- |
| `open` | `14o08011_ic_pair.abf` | 21.68 µs | 22.34 µs | ~3% slower (noise) |
| `open` | `18425108.abf` | 20.98 µs | 20.80 µs | ~1% faster (noise) |
| `read_all_sweeps_f32` | `14o08011_ic_pair.abf` | 3.679 ms | 3.685 ms | ~0% (noise) |
| `read_all_sweeps_f32` | `18425108.abf` | 509.5 µs | 512.7 µs | ~1% (noise) |
| `read_all_sweeps_raw` | `14o08011_ic_pair.abf` | 4.954 ms | 4.965 ms | ~0% (noise) |
| `read_all_sweeps_raw` | `18425108.abf` | 689.7 µs | 691.6 µs | ~0% (noise) |
| `read_all_sweeps_into` | `14o08011_ic_pair.abf` | 3.504 ms | 3.491 ms | ~0% (noise) |
| `read_all_sweeps_into` | `18425108.abf` | 511.5 µs | 512.0 µs | ~0% (noise) |

All deltas are within normal run-to-run noise, as expected since `ByteReader`
never sat on the per-sample decode path.

## Before / after [10] (idiomatic, minimal public API)

[10] only renames public methods and changes some parameter/return types
(`u32` → `usize`, `String`/`"nan"` → `Option<&str>`) via thin wrappers; no
decode logic changed. `cargo bench --bench read -- --quick` before (old API,
via `git stash`) vs. after (new API), same machine, back-to-back:

| Benchmark | Fixture | Change |
| --- | --- | --- |
| `open` | `14o08011_ic_pair.abf` | -6.5% (noise; single-digit-µs benchmark) |
| `open` | `18425108.abf` | +0.8% (noise) |
| `read_all_sweeps_f32` | `14o08011_ic_pair.abf` | -0.2% (noise) |
| `read_all_sweeps_f32` | `18425108.abf` | +0.1% (noise) |
| `read_all_sweeps_raw` | `14o08011_ic_pair.abf` | +0.2% (noise) |
| `read_all_sweeps_raw` | `18425108.abf` | +0.4% (noise) |
| `read_all_sweeps_into` | `14o08011_ic_pair.abf` | -0.1% (noise) |
| `read_all_sweeps_into` | `18425108.abf` | -0.03% (noise) |

Criterion reported "No change in performance detected" (p > 0.05) for every
benchmark. `cargo llvm-cov --fail-under-lines 80` reports 96.31% total line
coverage after this change.

## Before / after 0.6.0 (fast decode, all-channels API, `parallel` feature)

0.6.0 validates a sweep's whole byte range once and de-interleaves with fixed-stride,
vectorised kernels, adds `Abf::sweep_all_channels` / `Abf::read_sweep_all_channels_into`,
and adds the optional `parallel` feature. Measured by the maintainer's agent on a
different machine than the sections above (2-vCPU Intel Xeon @ 2.10GHz cloud VM,
rustc 1.95.0), so compare within this table only:
`cargo bench --bench read -- --warm-up-time 1 --measurement-time 3`.

| Benchmark | Fixture | 0.5.0 | 0.6.0 | 0.6.0 + `parallel` |
| --- | --- | --- | --- | --- |
| `open` | `14o08011_ic_pair` | 17.4 µs | 15.6 µs | 16.5 µs |
| `open` | `18425108` | 18.0 µs | 16.3 µs | 16.3 µs |
| `read_all_sweeps_f32` | `14o08011_ic_pair` | 5.13 ms | 1.73 ms | 2.10 ms |
| `read_all_sweeps_f32` | `18425108` | 697 µs | 142 µs | — |
| `read_all_sweeps_raw` | `14o08011_ic_pair` | 3.15 ms | 0.91 ms | 1.10 ms |
| `read_all_sweeps_raw` | `18425108` | 432 µs | 105 µs | 99 µs |
| `read_all_sweeps_into` | `14o08011_ic_pair` | 4.76 ms | 1.28 ms | 1.26 ms |
| `read_all_sweeps_into` | `18425108` | 643 µs | 141 µs | 158 µs |
| `read_all_channels_into` (new) | `14o08011_ic_pair` | n/a | 0.97 ms | 1.02 ms |
| `read_all_channels_into` (new) | `18425108` | n/a | 122 µs | 120 µs |
| `sweep_all_channels` (new) | `14o08011_ic_pair` | n/a | 5.94 ms | 5.60 ms |
| `sweep_all_channels` (new) | `18425108` | n/a | 165 µs | 172 µs |
| `sweep_iter` (copy via zip) | `14o08011_ic_pair` | 6.14 ms | 4.86 ms | 5.25 ms |
| `sweep_iter` (copy via zip) | `18425108` | 836 µs | 700 µs | 787 µs |

(`—`: not captured.)

- **Decode speed-up (~3-4.5x).** The wins on `read_all_sweeps_*` come from validating the
  sweep's byte range once instead of a computed offset and fallible bounds check per
  sample, and from fixed-stride kernels the compiler can vectorise.
- **`read_all_channels_into`** beats a loop of per-channel `read_sweep_into` calls by
  ~20-25% because it reads the interleaved data once instead of once per channel.
- **`sweep_all_channels`** on the 7.2 MB fixture is dominated by allocating two fresh
  2.4 MB `Vec`s per sweep. With glibc, freeing both at once returns their pages to the OS,
  so every call page-faults again (a standalone microbenchmark with no decoding at all
  reproduced this: 5.3 ms allocating both buffers vs 1.1 ms allocating one at a time).
  For repeated reads prefer `read_sweep_all_channels_into` with reused buffers.
- **`parallel`.** These numbers were taken with a 512K-sample threshold, before it was
  raised to 1,048,576. On this 2-vCPU VM it was neutral-to-slower on these fixtures, while
  a standalone microbenchmark of the decode kernel showed parallel wins from ~1M samples
  (1M: 376 → 239 µs with a reused buffer; 4M: 2.13 → 0.94 ms; 20M: 24.2 → 8.6 ms), hence
  the final threshold. With it, neither fixture's sweeps (600K and 250K samples) are
  parallelised.
- **Iterators.** `sweep_iter`/`raw_sweep_iter` are bound by the consumer (here a sequential
  `f32` add chain), so they are roughly at parity with 0.5.0. A buffered-block iterator
  variant was tried and was slower. Use `read_sweep_into` for throughput.

### Peak memory

`tests/memory.rs` asserts 0 bytes allocated for both `read_sweep_into` and
`read_sweep_all_channels_into` loops with reused buffers. `open` peaks are unchanged.

## Before / after [21] (positional reads instead of mmap)

[21] removes the memory map: `from_file` reads the header and metadata sections at open
and fetches sample data with positional reads (`read_at` / `seek_read`) through a 256 KiB
stack buffer. Big-file numbers are in the storage-backend results above. On the small
fixtures, which sit in the page cache, every read is now a system call plus a copy
instead of a plain memory access, and reading channels one at a time copies the
interleaved data once per channel, so reads are slower. Same machine as the storage
results, `cargo bench --bench read`, mmap at commit `94aeee8`:

| Benchmark | Fixture | mmap | pread | Change |
| --- | --- | ---: | ---: | ---: |
| `open` | `14o08011_ic_pair` | 34.1 µs | 27.5 µs | −19% |
| `open` | `18425108` | 33.5 µs | 29.4 µs | −12% |
| `read_all_sweeps_f32` | `14o08011_ic_pair` | 2.64 ms | 4.30 ms | +63% |
| `read_all_sweeps_f32` | `18425108` | 138 µs | 206 µs | +49% |
| `read_all_sweeps_raw` | `14o08011_ic_pair` | 1.48 ms | 2.73 ms | +85% |
| `read_all_sweeps_raw` | `18425108` | 74 µs | 140 µs | +89% |
| `read_all_sweeps_into` | `14o08011_ic_pair` | 1.28 ms | 2.62 ms | +106% |
| `read_all_sweeps_into` | `18425108` | 108 µs | 163 µs | +51% |
| `read_all_channels_into` | `14o08011_ic_pair` | 0.50 ms | 1.27 ms | +151% |
| `read_all_channels_into` | `18425108` | 63 µs | 95 µs | +50% |
| `sweep_all_channels` | `14o08011_ic_pair` | 2.64 ms | 3.55 ms | +35% |
| `sweep_all_channels` | `18425108` | 115 µs | 146 µs | +27% |
| `sweep_iter` | `14o08011_ic_pair` | 3.32 ms | 5.80 ms | +74% |
| `sweep_iter` | `18425108` | 427 µs | 627 µs | +47% |

The regression is accepted: on multi-GB recordings pread matches mmap (cold cache equal
or faster, warm `stream_all` 3-41% slower), random sweeps are 2x faster, and resident
memory no longer grows with the file. Small files read many times can use
`Abf::from_bytes(std::fs::read(path)?)`, which decodes straight from memory.

### Peak memory (`cargo test --release --test memory -- --nocapture --test-threads=1`)

| Fixture | `from_file` peak, mmap | `from_file` peak, pread | read one sweep |
| --- | ---: | ---: | ---: |
| `14o08011_ic_pair.abf` | 1,540 bytes | 6,644 bytes | 2,400,000 bytes (unchanged) |
| `18425108.abf` | 1,591 bytes | 10,542 bytes | 1,000,000 bytes (unchanged) |

`from_file` now keeps the header block and the metadata sections in memory (a few KB).
`read_sweep_into` and `read_sweep_all_channels_into` still allocate nothing.
