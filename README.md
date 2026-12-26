# sdmmc-async

An async, `no_std`, no-alloc SD card stack for embedded Rust: an SPI-mode card driver and FAT32 and exFAT filesystems (read-only unless the `write` feature is on), over [`embedded-hal-async`](https://docs.rs/embedded-hal-async).

It is not affiliated with the Embassy project. It works with Embassy's HALs because they implement `embedded-hal-async`, and with any other HAL that does.

## What is in it

- `BlockDevice`: an async trait over 512-byte blocks.
- `SpiSdCard`: an SD card in SPI mode over any `embedded_hal_async::spi::SpiDevice` (CMD0, CMD8, ACMD41, CMD58, CMD16, CMD59, CMD9, CMD17; CRC7 on commands and CRC16 on data blocks). A data token that arrives late is waited for, and a block that is damaged by chip select rising in the middle of it is read again inside the driver.
- `SdBusCard`: an SD card in SD bus mode, on a host controller's command line and one or four data lines (SDIO, SDMMC), over the `SdHost` trait a controller's driver implements: send a command, read a block, set the clock and the width (CMD0, CMD8, ACMD41, CMD2, CMD3, CMD9, CMD7, CMD16, ACMD6, CMD17; default speed, up to 25 MHz). The controller checks the CRCs; a block that fails its CRC is read again. On hardware it has mounted and read one card on one controller (below).
- `Volume`: a mounted volume, FAT32 or exFAT detected from the boot sector, with one API for both: open the root or a path, list a directory, read a file, seek.
- With the `write` feature: `BlockWrite` and card block writes (CMD24), and on `Volume` writing and appending to files, truncating, creating, removing and renaming files and directories (long names included), and `sync`.
- With the `test-support` feature (needs `std`): a RAM card and FAT32 and exFAT image builders, for the tests of crates that use this one.

## Features

| Feature | Default | What it builds |
|---|---|---|
| `fat32` | yes | the FAT32 reader |
| `exfat` | yes | the exFAT reader |
| `write` | no | writing: the `BlockWrite` trait, `SpiSdCard` and `SdBusCard` writes (CMD24), and file and directory changes on FAT32 and exFAT |
| `test-support` | no | a RAM card and image builders (needs `std`) |

Leave a filesystem out to save its code: `default-features = false, features = ["fat32"]`. With neither, `Volume`, `File`, `Directory`, `DirEntry` and `Name` are not built at all and only `BlockDevice` and `SpiSdCard` remain (a card as raw blocks). A card holding a filesystem that is not built in fails to mount with `Error::FilesystemNotEnabled`, so an embedder can tell it from a damaged card.

## Example

```rust,ignore
use sdmmc_async::{SpiSdCard, Volume};

// `spi` is an `embedded_hal_async::spi::SpiDevice<u8>` (a chip select on a shared bus), `delay` a `DelayNs`.
// The card needs at least 74 clock cycles with chip select high first: `send_init_clocks(&mut bus)` does that.
let card = SpiSdCard::new(spi, delay).await?;
let mut volume = Volume::mount(card).await?;
let mut file = volume.open_file("GCODE/BENCHY.GCO").await?;
let mut buffer = [0u8; 512];
let read = volume.read_file(&mut file, &mut buffer).await?;
```

## Writing

```rust,ignore
// With the `write` feature, and a card that is `BlockWrite` (`SpiSdCard` is).
volume.create_dir("LOGS").await?;
let mut log = volume.create_file("LOGS/run-0001.csv").await?;
volume.write_file(&mut log, b"t,value\n").await?;
volume.write_file(&mut log, b"0,42\n").await?;
volume.flush_file(&mut log).await?;      // the file's size is now on the card
volume.rename("LOGS/run-0001.csv", "LOGS/done.csv").await?;
volume.sync().await?;                    // the volume is marked cleanly unmounted
```

What to know before trusting it with data:

- **Flush and sync.** `write_file` puts the data and the allocation on the card at once but the directory entry (size, first cluster, times) only when you call `flush_file` (or `set_len`, which flushes when it shortens). A PC reading the card sees a file as it was at its last flush. `sync` marks the volume cleanly unmounted and, on FAT32, updates the free-space count; it does **not** flush open files, so flush each one first. Until `sync` runs, a PC will offer to check the card. A volume that was already marked in use when it was mounted (a writer before this one did not finish) stays marked, on both filesystems: only a checker should say it is fine.
- **No journal, an order instead.** A new cluster is taken in the FAT (or bitmap) first, then the data goes into it, then the directory entry that makes it visible. A cut in power loses the last write, and can leave clusters allocated that nothing refers to (a checker reclaims them) or a shortened file whose clusters are not freed yet; it does not damage other files. An entry set that crosses a sector boundary can be left half written, which readers ignore and a checker offers to delete.
- **Renames.** A rename whose old and new entries are the same size and lie within one sector (a change of case, a name of about the same length) is a single sector write: after a cut the file has its old name or its new one. Any other rename (a move to another directory, or a name that needs a different number of entries) writes the new entries and then removes the old, so a cut can leave the file under both names. The data is intact under either, but both `fsck.vfat` and `fsck.exfat` call that a cross-link and offer to truncate one of the two to zero, so run a check, not a "fix", after a power cut during a move.
- **Open handles.** A `File` is plain data and not tied to a `Volume`. After `remove_file`, `rename` or `remove_dir` on it, do not use it again, and never use it on another volume (it would overwrite unrelated places on that card). Two handles to one file do not see each other's writes; flush one and reopen the other.
- **Time.** There is no clock here: everything is stamped 1980-01-01 until you give the volume one with `set_clock(fn() -> Timestamp)`.
- **Names.** At most 255 bytes of UTF-8 (`Error::NameTooLong`; a name of 255 UTF-16 units that is longer in bytes is refused, because this crate could not read it back); not `\ / : * ? " < > |` or control characters; no trailing dot or space. FAT32 gets 8.3 aliases (`LONG-F~1.TXT`) as Windows would make them. Lookup is case-insensitive for ASCII only; on exFAT, creating `"é"` next to `"É"` is not refused, though a PC treats them as the same name.
- **Files this crate creates on exFAT** are always FAT-chained. Contiguous (no FAT chain) files written by other tools stay contiguous while they can grow in place, and become chained when they cannot.
- **Limits.** A FAT32 file is at most 4 GiB less one byte (`Error::FileTooLarge`; a write that would cross it is cut short there). No formatting, no FAT12 or FAT16, no TexFAT (on exFAT only the first FAT is written). A file is written a sector at a time (CMD24); multi-block writes are not used yet, so throughput is bounded by the card's per-block write time (about 125 KiB/s for 1000-byte writes at 16 MHz on the card tried).

## Examples

[`examples/rp2040`](https://github.com/michielbaird/sdmmc-async/tree/main/examples/rp2040) (Raspberry Pi Pico) and [`examples/rp2350`](https://github.com/michielbaird/sdmmc-async/tree/main/examples/rp2350) (Pico 2) are Embassy programs that bring up a card on SPI0, list its root directory and print a file. Each also has `write_check` (block writes on a block that looks unused, put back afterwards) and `write_files` (creates, writes, renames, shortens and removes files under `SDTEST/`, leaving the card as found; it stops if `SDTEST` exists). Each is its own crate (`cd examples/rp2040 && cargo run --release`, with a probe and `probe-rs`); the wiring is at the top of its `main.rs`. CI only builds them; both have been run on a Pico and a Pico 2 with an SDHC card formatted exFAT or FAT32.

## Memory

Everything here is `async`, so what an operation needs while it waits is part of its future, and a future lives wherever you await it (in Embassy, inside the task's own future). Sizes measured on `thumbv6m-none-eabi`, release, rustc 1.100.0, `SpiSdCard` over an RP2040 `Spi` in an `ExclusiveDevice`, FAT32 and exFAT both built, with `RUSTC_BOOTSTRAP=1 cargo rustc --release -- -Zprint-type-sizes`:

| Future | Bytes |
|---|---|
| `SpiSdCard::new()` | 3,040 |
| `Volume::mount()` | 3,704 |
| `Volume::open_file()` | 1,416 |
| `Volume::next_entry()` | 1,232 |
| `Volume::read_file()` | 536 |
| with `write`: `rename()` | 4,464 |
| with `write`: `create_file()` / `create_dir()` | 3,936 |
| with `write`: `remove_file()` / `remove_dir()` | 2,912 / 2,968 |
| with `write`: `set_len()` / `flush_file()` / `write_file()` | 2,488 / 2,368 / 1,192 |
| with `write`: `SpiSdCard` block write | 336 |

The card itself, `SpiSdCard`, is 2,588 bytes of which 2,571 are the scratch buffer one read uses. It has to be that big: a card's delay before it starts a block is fixed in time, so in bytes it grows with the SPI clock, and on the card tried at 16 MHz most reads had more than 512 idle bytes before the data and the longest had 1,661. The buffer holds those clocks so that chip select stays low through the whole read. A smaller buffer would put fast clocks back on the polling fallback, which strict cards do not tolerate.

`mount` holds the card once, plus about 1 KB of work space (a mount used to be 15.5 KB because each layer held its own copy of the card). The tests in `tests/future_size.rs` fail if a future grows past those shapes.

A mounted `Volume<SpiSdCard<..>>` is 3,136 bytes (the card, a 512-byte sector cache and the geometry; a little more with `write`).

For Embassy: a task's future holds whatever it keeps across an `.await`, so a task that holds a volume and awaits one operation at a time is about the volume, the largest future it awaits (`mount` at 3.7 KB, otherwise about 1.4 KB, more with `write`) and its own variables. With `embassy-executor` 0.8 and later each task's future is its own static, so that is what it adds to RAM and there is no arena to size. With 0.7 and earlier the tasks share an arena set by the `task-arena-size-*` features, which has to hold the sum of all the tasks' futures.

## Limits

- No formatting; writing needs the `write` feature (see above).
- exFAT: no TexFAT, ASCII-only case-insensitive name lookup (non-ASCII names open case-sensitively), 512-byte sectors.
- SDXC cards work if formatted exFAT; SDHC cards work as FAT32 or exFAT. No FAT12 or FAT16.
- SD bus mode (`SdBusCard`) is at the default speed only (no high-speed switch, no multi-block transfers), and needs a host controller driver that implements `SdHost` (none is in this crate). No SDIO function cards, no MMC.

## Tested

- Host tests against a fake SPI card with injectable faults (a silent card, a bad CRC, corrupt data, card removal), synthetic images, and images written by tools that are not this crate: `mkfs.vfat` and `mtools` (`mcopy`, `mmd`) for FAT32, and `mkfs.exfat` (exfatprogs) and `ferrosys` (a filesystem-writing tool; optional) for exFAT. Those tests skip, with a message, for any tool that is not installed, so `cargo test` passes without them. They look on `PATH`; to use a tool tree elsewhere, set `SDMMC_FS_TOOLS` to a root with `sbin/mkfs.vfat`, `usr/bin/mcopy`, `usr/bin/mmd` and `usr/sbin/mkfs.exfat`, and `SDMMC_FERROSYS` to the `ferrosys` binary.
- `SdBusCard`, on the host: a simulated card in SD bus mode that follows the card's states and records protocol violations (a command too fast before the card has its address, mismatched data lines, a wrong reply type, byte addressing off a block): SDHC, SDSC and pre-version-2 cards, a slow power-up, an empty slot, a pulled card, CRC failures, and with `write` the busy wait and a card error.
- `SdBusCard`, on hardware: one run on a GD32F103 board's SDIO controller (driven by register, outside this crate), one 8 GB SDHC card formatted FAT32, four data lines at 12 MHz: the card came up, the volume mounted, directories listed and the first block of two files read. Not tried: whole files, writing, other cards, SDSC and SDXC, hot removal.
- On hardware, in throwaway bring-up images: an STM32F407 board and an RP2040 board, SDHC cards formatted FAT32 and exFAT, SPI modes 0 and 3, 1 to 16 MHz. Other cards, brands and hot removal have not been tried.
- Writing, on the host: the same scenarios on both filesystems (overwrite, append across clusters, truncate and extend, a full volume, create, remove, rename and move, long and Unicode names, directories that grow, files that stop being contiguous), random sequences of operations compared with an in-memory model, `fsck.vfat` and `fsck.exfat` over volumes this crate wrote, and a power cut at every write of a sequence of operations and at every write of each kind of rename (`SDMMC_POWER_LOSS_STRIDE=1` checks every cut of the sequence; the default checks every fifth), with the checker run after each.
- Writing, on hardware: an RP2350 board (Pico 2) with one SDHC card formatted exFAT, at 16 MHz: block writes, and `write_files`. Not tried: FAT32 on hardware, other cards, other boards, power cuts.

To check every combination: `for f in "" "--no-default-features" "--no-default-features --features fat32" "--no-default-features --features exfat"; do cargo test --features test-support,write $f; cargo test --features test-support $f; done`.

## Minimum Rust

1.87.

## Licence

Licensed under either of the Apache License, Version 2.0 ([LICENSE-APACHE](https://github.com/michielbaird/sdmmc-async/blob/main/LICENSE-APACHE)) or the MIT licence ([LICENSE-MIT](https://github.com/michielbaird/sdmmc-async/blob/main/LICENSE-MIT)) at your option. Unless you say otherwise, any contribution you submit for inclusion is dual licensed as above, without additional terms.
