//! The futures this crate returns are held by the caller, on an MCU often in a small task arena. These tests put a ceiling on
//! their size, so a change that makes one grow (typically by passing a large value by value through several `async fn`s,
//! each of which holds its arguments for as long as its future lives) is noticed.

mod support;

use core::future::Future;

use sdmmc_async::testing::RamCard;
#[cfg(feature = "write")]
use sdmmc_async::BlockWrite;
use sdmmc_async::{BlockDevice, File, Volume, BLOCK_SIZE};
use support::{exfat_image, fat32_image, FileSpec};

/// A device that is large to move, like `SpiSdCard` with its 2.5 KiB scratch buffer. A future that holds more than one copy
/// of it shows up as a multiple of its size.
struct BigDevice {
    card: RamCard,
    _padding: [u8; BIG],
}

const BIG: usize = 4096;

impl BigDevice {
    fn new(image: Vec<u8>) -> Self {
        Self {
            card: RamCard::new(image),
            _padding: [0; BIG],
        }
    }
}

#[cfg(feature = "write")]
impl BlockWrite for BigDevice {
    async fn write_block(
        &mut self,
        block: u32,
        buffer: &[u8; BLOCK_SIZE],
    ) -> Result<(), Self::Error> {
        self.card.write_block(block, buffer).await
    }
}

impl BlockDevice for BigDevice {
    type Error = <RamCard as BlockDevice>::Error;

    async fn read_block(
        &mut self,
        block: u32,
        buffer: &mut [u8; BLOCK_SIZE],
    ) -> Result<(), Self::Error> {
        self.card.read_block(block, buffer).await
    }

    async fn num_blocks(&mut self) -> Result<u32, Self::Error> {
        self.card.num_blocks().await
    }
}

fn size_of_future<F: Future>(future: &F) -> usize {
    core::mem::size_of_val(future)
}

fn block_on<F: Future>(future: F) -> F::Output {
    support::block_on(future)
}

fn fat32() -> Vec<u8> {
    fat32_image(
        false,
        &[FileSpec {
            name: "HELLO.TXT",
            short: "HELLO   TXT",
            long: false,
            data: b"hello",
        }],
    )
}

fn exfat() -> Vec<u8> {
    exfat_image(&[support::ExFileSpec {
        name: "HELLO.TXT",
        data: b"hello",
        no_fat_chain: false,
    }])
}

/// Mount may hold the device once, plus work space for the boot sectors. What it must not do is hold the device again for
/// each layer it calls through: that is what made it 15 KB on a card with a 2.5 KB buffer.
#[test]
fn mount_holds_the_device_once() {
    for (name, image) in [("fat32", fat32()), ("exfat", exfat())] {
        let device = BigDevice::new(image);
        let future = Volume::mount(device);
        let size = size_of_future(&future);
        let ceiling = core::mem::size_of::<BigDevice>() + 2 * 1024;
        assert!(
            size <= ceiling,
            "{name}: the mount future is {size} bytes; the device is {} and the ceiling {ceiling}",
            core::mem::size_of::<BigDevice>()
        );
        drop(future);
    }
}

/// Once mounted, the operations borrow the volume: they do not hold the device, and stay small however big it is.
#[test]
fn operations_on_a_mounted_volume_stay_small_whatever_the_device() {
    for (name, image) in [("fat32", fat32()), ("exfat", exfat())] {
        let mut volume = block_on(Volume::mount(BigDevice::new(image))).unwrap();
        let mut file: File = block_on(volume.open_file("HELLO.TXT")).unwrap();
        let mut buffer = [0u8; 16];
        let mut dir = volume.open_root();

        let sizes = [("open_file", size_of_future(&volume.open_file("HELLO.TXT")))];
        for (operation, size) in sizes {
            assert!(size <= 4096, "{name}: {operation} is {size} bytes");
        }
        let read = size_of_future(&volume.read_file(&mut file, &mut buffer));
        assert!(read <= 4096, "{name}: read_file is {read} bytes");
        let next = size_of_future(&volume.next_entry(&mut dir));
        assert!(next <= 4096, "{name}: next_entry is {next} bytes");
        let seek = size_of_future(&volume.seek(&mut file, 0));
        assert!(seek <= 4096, "{name}: seek is {seek} bytes");
    }
}

/// None of those futures contains the 4 KiB device: a mounted volume's operations are about the same size for a small one
/// (the difference is the device's own read future).
#[test]
fn operation_futures_do_not_depend_on_the_device_size() {
    let mut small = block_on(Volume::mount(RamCard::new(fat32()))).unwrap();
    let mut big = block_on(Volume::mount(BigDevice::new(fat32()))).unwrap();
    let small_open = size_of_future(&small.open_file("HELLO.TXT"));
    let big_open = size_of_future(&big.open_file("HELLO.TXT"));
    assert!(
        small_open.abs_diff(big_open) <= 256,
        "open_file is {small_open} bytes for a small device and {big_open} for a big one"
    );
}

/// The card's futures: bringing it up holds the card (with its scratch buffer) once, and a block read borrows it.
#[test]
fn the_spi_card_futures_stay_small() {
    use sdmmc_async::SpiSdCard;
    use support::SpiBench;

    type Card = SpiSdCard<support::SimSpi, support::SimDelay>;
    let bench = SpiBench::new(fat32(), true);

    let new = SpiSdCard::new(bench.spi(), bench.delay());
    let new_size = size_of_future(&new);
    let card_size = core::mem::size_of::<Card>();
    eprintln!("SpiSdCard is {card_size} bytes, new() is {new_size}");
    assert!(
        new_size <= card_size + 1024,
        "new() is {new_size} bytes for a card of {card_size}: it holds the card more than once"
    );
    let mut card: Card = block_on(new).unwrap();

    let mut block = [0u8; BLOCK_SIZE];
    let read = size_of_future(&card.read_block(0, &mut block));
    eprintln!("read_block() is {read}");
    assert!(read <= 1024, "read_block() is {read} bytes");
}

/// The write operations borrow the volume like the read ones do, but build directory entries on the stack, so they are
/// bigger. Capped here (measured on the host; the MCU numbers are in the README) so that they do not grow quietly.
#[cfg(feature = "write")]
#[test]
fn the_write_operations_stay_within_their_budget() {
    for (name, image) in [("fat32", fat32()), ("exfat", exfat_writable())] {
        let mut volume = block_on(Volume::mount(BigDevice::new(image))).unwrap();
        let mut file: File = block_on(volume.create_file("A.TXT")).unwrap();
        let data = [0u8; 16];
        // One at a time: each future borrows the volume.
        macro_rules! measure {
            ($operation:literal, $future:expr) => {
                let size = size_of_future(&$future);
                assert!(size <= 8192, "{name}: {} is {size} bytes", $operation);
            };
        }
        measure!("write_file", volume.write_file(&mut file, &data));
        measure!("flush_file", volume.flush_file(&mut file));
        measure!("set_len", volume.set_len(&mut file, 0));
        measure!("create_file", volume.create_file("B.TXT"));
        measure!("create_dir", volume.create_dir("D"));
        measure!("remove_file", volume.remove_file("A.TXT"));
        measure!("remove_dir", volume.remove_dir("D"));
        measure!("rename", volume.rename("A.TXT", "C.TXT"));
        measure!("sync", volume.sync());
    }
}

#[cfg(feature = "write")]
fn exfat_writable() -> Vec<u8> {
    support::exfat_image_writable(&[])
}
