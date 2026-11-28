# Changelog

## Unreleased

- `Volume::mount()`'s future is 3.7 KB instead of 15.5 KB on an RP2040 (it held several copies of the card, which is 2.6 KB with its scratch buffer). `mount` is now a plain function returning `impl Future` (callers `.await` it as before). `tests/future_size.rs` guards the sizes. README: a Memory section with the measured sizes.

## 0.1.0

First release: an SPI-mode SD card driver (`SpiSdCard`), the `BlockDevice` trait, and a read-only FAT32 and exFAT `Volume`, behind the `fat32` and `exfat` features (both on by default). `Error` and `SpiError` are `#[non_exhaustive]`.
