# RaptorQ - Changelog

## 3.0.0 - Unreleased
* Breaking change: `Encoder::new()`, `Encoder::with_defaults()`, `EncoderBuilder::build()`,
  `SourceBlockEncoder::new()` and `SourceBlockEncoder::with_encoding_plan()` now take
  `impl Into<Cow<'a, [u8]>>` to reuse owned buffers
* Breaking change: `Encoder::get_encoded_packets()`, `SourceBlockEncoder::source_packets()`
  and `SourceBlockEncoder::repair_packets()` now return iterators instead of vectors
* Breaking change: `Encoder::get_block_encoders()` now returns a slice instead of a vector reference
* Breaking change: replace the `python` feature with a separate `raptorq-python` crate
* Breaking change: `Encoder::new()` now requires the input length to match `transfer_length()`
* Deprecate `calculate_block_offsets()` in favor of `ObjectTransmissionInformation::source_block_offsets()`
* Deprecate `EncoderBuilder::set_max_packet_size()` in favor of `set_max_symbol_size()`
* Reduce memory usage of encoding plans
* Improve encoding and decoding performance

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
