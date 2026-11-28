# Changelog

## Unreleased

- New `write` feature (off by default): the `BlockWrite` trait; block writes on `SpiSdCard` (CMD24, with the data response, the busy wait and a repeat on a CRC-error response); a writable `RamCard` with `lose_power_after` for tests.
- With `write`, on both FAT32 and exFAT: `Volume::write_file`, `flush_file`, `set_len`, `sync`, `set_clock`, `create_file`, `create_dir`, `remove_file`, `remove_dir`, `rename`; `Timestamp`.
- New `Error` variants: `NoSpace`, `AlreadyExists`, `NotEmpty`, `FileTooLarge`, `InvalidOperation` (`NameTooLong`, already there, is now returned for names over 255 bytes); new `SpiError::WriteRejected`.
- Examples `write_check` and `write_files` for the RP2040 and RP2350.
- `Volume::mount()`'s future is 3.7 KB instead of 15.5 KB on an RP2040 (it held several copies of the card, which is 2.6 KB with its scratch buffer). `mount` is now a plain function returning `impl Future` (callers `.await` it as before). `tests/future_size.rs` guards the sizes. README: a Memory section with the measured sizes.

## 0.1.0

First release: an SPI-mode SD card driver (`SpiSdCard`), the `BlockDevice` trait, and a read-only FAT32 and exFAT `Volume`, behind the `fat32` and `exfat` features (both on by default). `Error` and `SpiError` are `#[non_exhaustive]`.
