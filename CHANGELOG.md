# RaptorQ - Changelog

## 3.0.0 - Unreleased

## Encoder improvements

This release lets the encoder reuse the input buffer and reduces the memory used by encoding plans

Breaking changes:
* `Encoder::new()`, `Encoder::with_defaults()`, `EncoderBuilder::build()`,
  `SourceBlockEncoder::new()` and `SourceBlockEncoder::with_encoding_plan()` take
  `impl Into<Cow<'a, [u8]>>` instead of `&[u8]`. Slices still work. If the argument relied on
  coercion to a slice, pass `&data[..]`
* With the `benchmarking` feature, `IntermediateSymbolDecoder::new()` requires the HDPC
  rows from `generate_constraint_matrix()` in their original order. It panics if any HDPC
  symbol is nonzero

Performance improvements:
* Pass a `Vec<u8>` by value to let the encoder reuse it for a single source block with one
  sub-block. Padding may require growing the buffer
* Reduce the size of each operation in an encoding plan from 32 to 16 bytes on 64-bit platforms.
  The serialized format is unchanged
* Use the GAMMA recurrence for the HDPC rows to reduce the number of symbol operations by
  25-33% for large blocks
* Speed up `SourceBlockEncoder::repair_packets()` by looking up encoding parameters once per
  call instead of once per packet
* Align zero-initialized symbol buffers to 64 bytes for SIMD operations
* Remove a bounds check when adding binary matrix rows

Internal changes:
* Publish to crates.io and PyPI from GitHub Actions with Trusted Publishing

## 2.0.2 - 2026-11-19
* Fix build on 32-bit ARM
* Add GFNI SIMD acceleration on x86
* Minor encoding performance improvements
* Python: release the GIL during encoding and decoding
* Python: require Python 3.8 or newer

## 2.0.1 - 2026-03-09
* Speed up encoding by about 4x for small symbol counts and up to 2x in some other cases

## 2.0.0 - 2024-03-16

Breaking changes:
* Fix the assignment of `PayloadId` to match RFC 6330
* Rename `new2()` to `new()` and `with_encoding_plan2()` to `with_encoding_plan()` to replace
  the deprecated methods

## 1.8.1 - 2024-03-05
* Fix a misaligned pointer error on ARM

## 1.8.0 - 2023-11-26
* Support `no_std` environments
* Fix a panic when generating packets smaller than 32 bytes

## 1.7.0 - 2022-05-17
* NEON support on aarch64 no longer requires nightly Rust

## 1.6.5 - 2022-02-08
* Make `extended_source_block_symbols()` public

## 1.6.4 - 2021-07-29
* Fix a panic when decoding certain combinations of repair packets

## 1.6.3 - 2021-02-18
* Improve encoding and decoding performance by about 20%
* Add support for ARM. Enable NEON with nightly Rust and the `use_neon` feature flag for
  about a 3x speedup

## 1.6.2 - 2021-01-16
* Improve encoding and decoding performance by about 10% for large symbol counts
* Python: support all future Python 3.x versions

## 1.6.1 - 2020-12-09
* Speed up encoding and decoding by about 1.1x to 1.5x depending on the symbol count

## 1.6.0 - 2020-10-24
* Make `partition()` public to support custom encoders and decoders
* Make `ObjectTransmissionInformation` implement `Copy`

## 1.5.0 - 2020-10-17
* Minor performance optimizations
* Make `serde` optional and add the `serde_support` feature to enable it, disabled by default

## 1.4.2 - 2020-06-24
* Fix a crash when encoding messages with exactly 56403 symbols in a block

## 1.4.1 - 2020-03-29
* Fix a crash when decoding certain large messages

## 1.4.0 - 2020-03-22
* Add `calculate_block_offsets()` to support custom encoders

## 1.3.1 - 2020-03-14
* Fix the encoder assigning the wrong block IDs for certain large message sizes

## 1.3.0 - 2020-03-06
* Add support for sub-blocks

## 1.2.0 - 2020-02-03
* Add support for saving and reusing an encoding plan for a given number of symbols to speed up
  encoding

## 1.1.0 - 2020-01-19
* Improve performance by about 1.5x for more than 250 symbols and 2x for more than 5000 symbols
* Add support for `serde`

## 1.0.0 - 2020-01-07

Initial stable release. RFC 6330 sub-blocks are not yet supported.
