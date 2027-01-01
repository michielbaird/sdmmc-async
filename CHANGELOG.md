# Changelog

## 0.3.2 - 2027-01-01

A small fix for SD cards in SPI mode. No API changes.

- `SpiSdCard`: a read whose data block never starts (the card accepted the command, then sent nothing for the whole wait) now fails with `SpiError::Timeout`, as its documentation says, instead of `SpiError::BadResponse(0xff)`. 0xff is the idle byte, not a response. 0.3.0 and 0.3.1 did the same.
- The repository was moved: its history was rewritten (commit author addresses only; no file changed) and it was created again at the same address. Issue and pull request numbers before this release refer to the old repository, so the report behind 0.3.1 is now described rather than linked. The crates.io packages for 0.1.0 to 0.3.1 record commit IDs from the old history; tags `v0.1.0` to `v0.3.1` mark the matching commits in the new one.

## 0.3.1 - 2026-12-26

A fix for SD cards in SPI mode that start a block late. No API changes.

- `SpiSdCard`: a block that starts late no longer fails on a card that keeps sending it, less a byte or two, after chip select rises (reported against 0.3.0). The wait for a late data token is now done in transactions several blocks long instead of one byte at a time, so the block usually arrives inside one chip-select assertion and costs no repeat. After a failed read the rest of the block is clocked out before the command is repeated, the token window follows the longest of the last four gaps instead of the last one, and a byte that is not a data token no longer changes it.
- The cost: on the card measured (128 GB, on an STM32H723), a normal read takes about 0.1 ms longer than with 0.3.0 at every clock from 1 to 26 MHz (1.25 ms instead of 1.14 ms at 8.6 MHz), because the wider window is clocked on every read.
- Tested on that card with 47,000 reads, part of them with chip select made to rise before or inside the block: none failed or returned wrong data. The card from the report has not been tried with this version.

## 0.3.0 - 2026-12-13

SD bus mode arrives: `SdBusCard`, for SDIO and SDMMC host controllers. Nothing that worked in 0.2.0 needs to change; the additions are new types only. A minor-version bump because of the size of the addition, as for 0.2.0.

- New `SdBusCard`: an SD card in SD bus mode (the command line and one or four data lines of an SDIO or SDMMC host controller), as a `BlockDevice` and, with `write`, a `BlockWrite`. A host controller's driver implements the new `SdHost` trait (`command`, `read`, `write`, `set_clock`, `set_wide`), with `ReplyKind` and `HostFailure`; the card's errors are `SdBusError`. SDSC, SDHC and SDXC at the default speed (up to 25 MHz); no high-speed switch, no multi-block transfers, no card detect. Tested against a simulated card that follows the card's state machine and records protocol violations; on hardware, one run: a GD32F103's SDIO controller, one 8 GB SDHC card formatted FAT32, four lines at 12 MHz, mount, listings and the first block of two files.

## 0.2.0 - 2026-11-28

Writing arrives, behind the `write` feature, and `Volume::mount()` gets four times smaller. Nothing that worked in 0.1.0 needs to change: the new `Error` and `SpiError` variants are covered by `#[non_exhaustive]`, and `mount` still `.await`s the same way. A minor-version bump because of the size of the addition, and because `mount` is now a plain function returning `impl Future` instead of an `async fn`.

- New `write` feature (off by default): the `BlockWrite` trait; block writes on `SpiSdCard` (CMD24, with the data response, the busy wait and a repeat on a CRC-error response); a writable `RamCard` with `lose_power_after` for tests.
- With `write`, on both FAT32 and exFAT: `Volume::write_file`, `flush_file`, `set_len`, `sync`, `set_clock`, `create_file`, `create_dir`, `remove_file`, `remove_dir`, `rename`; `Timestamp`.
- New `Error` variants: `NoSpace`, `AlreadyExists`, `NotEmpty`, `FileTooLarge`, `InvalidOperation` (`NameTooLong`, already there, is now returned for names over 255 bytes); new `SpiError::WriteRejected`.
- Examples `write_check` and `write_files` for the RP2040 and RP2350.
- `Volume::mount()`'s future is 3.7 KB instead of 15.5 KB on an RP2040 (it held several copies of the card, which is 2.6 KB with its scratch buffer). `mount` is now a plain function returning `impl Future` (callers `.await` it as before). `tests/future_size.rs` guards the sizes. README: a Memory section with the measured sizes.

## 0.1.0

First release: an SPI-mode SD card driver (`SpiSdCard`), the `BlockDevice` trait, and a read-only FAT32 and exFAT `Volume`, behind the `fat32` and `exfat` features (both on by default). `Error` and `SpiError` are `#[non_exhaustive]`.
