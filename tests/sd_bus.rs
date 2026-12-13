mod support;

use sdmmc_async::{BlockDevice, SdBusCard, SdBusError, Volume, BLOCK_SIZE};
use support::{block_on, fat32_image, read_all, BusBench, BusFaults, FileSpec, SimDelay, SimHost};

type Card = SdBusCard<SimHost, SimDelay>;

const RUN_HZ: u32 = 12_000_000;

fn hello_image() -> Vec<u8> {
    fat32_image(
        false,
        &[FileSpec {
            name: "HELLO.TXT",
            short: "HELLO   TXT",
            long: false,
            data: b"Hello on four lines\n",
        }],
    )
}

fn card(bench: &BusBench) -> Card {
    block_on(SdBusCard::new(bench.host(), SimDelay, RUN_HZ, true)).unwrap()
}

fn failure(bench: &BusBench) -> SdBusError<()> {
    match block_on(SdBusCard::new(bench.host(), SimDelay, RUN_HZ, true)) {
        Ok(_) => panic!("the card came up"),
        Err(error) => error,
    }
}

fn block_of(image: &[u8], block: usize) -> &[u8] {
    &image[block * BLOCK_SIZE..][..BLOCK_SIZE]
}

#[test]
fn mounts_a_high_capacity_card_and_reads_a_file() {
    let bench = BusBench::new(hello_image(), true);
    let card = card(&bench);
    assert!(card.is_high_capacity());
    assert_eq!(card.blocks(), 1024);
    let mut volume: Volume<Card> = block_on(Volume::mount(card)).unwrap();
    let mut file = block_on(volume.open_file("HELLO.TXT")).unwrap();
    assert_eq!(read_all(&mut volume, &mut file), b"Hello on four lines\n");
    assert!(bench.reads() > 0);
    assert_eq!(bench.violations(), Vec::<String>::new());
}

#[test]
fn a_standard_capacity_card_is_addressed_by_byte_and_told_the_block_length() {
    let image = hello_image();
    let bench = BusBench::new(image.clone(), false);
    let mut card = card(&bench);
    assert!(!card.is_high_capacity());
    assert_eq!(card.blocks(), 512);
    assert!(bench.commands().contains(&16));
    let mut buffer = [0u8; BLOCK_SIZE];
    for block in [0, 1, 511] {
        block_on(card.read_block(block, &mut buffer)).unwrap();
        assert_eq!(buffer, block_of(&image, block as usize));
    }
    assert_eq!(bench.violations(), Vec::<String>::new());
}

#[test]
fn the_card_is_identified_at_400_khz_then_runs_wide_at_the_clock_asked_for() {
    let bench = BusBench::new(hello_image(), true);
    card(&bench);
    // The bench records a command sent faster than 400 kHz before the card has its address, or on mismatched lines.
    assert_eq!(bench.violations(), Vec::<String>::new());
    assert_eq!(bench.clock_hz(), RUN_HZ);
    assert_eq!(bench.wide(), (true, true));
    assert_eq!(bench.commands(), [0, 8, 55, 41, 2, 3, 9, 7, 55, 6]);
}

#[test]
fn a_clock_above_the_default_speed_is_capped_and_one_line_stays_one_line() {
    let bench = BusBench::new(hello_image(), true);
    let mut card = block_on(SdBusCard::new(bench.host(), SimDelay, 48_000_000, false)).unwrap();
    assert_eq!(bench.clock_hz(), 25_000_000);
    assert_eq!(bench.wide(), (false, false));
    let mut buffer = [0u8; BLOCK_SIZE];
    block_on(card.read_block(0, &mut buffer)).unwrap();
    assert_eq!(bench.violations(), Vec::<String>::new());
}

#[test]
fn a_card_older_than_version_2_comes_up_without_the_interface_condition() {
    let image = hello_image();
    let bench = BusBench::new(image.clone(), false);
    bench.set_legacy();
    let mut card = card(&bench);
    assert!(!card.is_high_capacity());
    let mut buffer = [0u8; BLOCK_SIZE];
    block_on(card.read_block(3, &mut buffer)).unwrap();
    assert_eq!(buffer, block_of(&image, 3));
    assert_eq!(bench.violations(), Vec::<String>::new());
}

#[test]
fn a_card_that_powers_up_slowly_is_waited_for_and_one_that_never_does_times_out() {
    let bench = BusBench::new(hello_image(), true);
    bench.set_faults(BusFaults {
        power_up_polls: 50,
        ..BusFaults::default()
    });
    card(&bench);
    let bench = BusBench::new(hello_image(), true);
    bench.set_faults(BusFaults {
        power_up_polls: u32::MAX,
        ..BusFaults::default()
    });
    assert_eq!(failure(&bench), SdBusError::Timeout);
}

#[test]
fn an_empty_slot_times_out_and_gives_the_host_back_for_the_next_card() {
    let bench = BusBench::new(hello_image(), true);
    bench.set_present(false);
    let Err((host, error)) = block_on(SdBusCard::init(bench.host(), SimDelay, RUN_HZ, true)) else {
        panic!("a card came up in an empty slot");
    };
    assert_eq!(error, SdBusError::Timeout);
    bench.set_present(true);
    let card = block_on(SdBusCard::new(host, SimDelay, RUN_HZ, true)).unwrap();
    assert_eq!(card.blocks(), 1024);
}

#[test]
fn a_card_that_publishes_address_zero_is_asked_again() {
    let bench = BusBench::new(hello_image(), true);
    bench.set_faults(BusFaults {
        zero_addresses: 1,
        ..BusFaults::default()
    });
    card(&bench);
    assert_eq!(
        bench.commands().iter().filter(|index| **index == 3).count(),
        2
    );
    assert_eq!(bench.violations(), Vec::<String>::new());
}

#[test]
fn a_block_that_fails_its_crc_is_read_again_and_one_that_keeps_failing_is_an_error() {
    let image = hello_image();
    let bench = BusBench::new(image.clone(), true);
    let mut card = card(&bench);
    let mut buffer = [0u8; BLOCK_SIZE];
    bench.set_faults(BusFaults {
        crc_errors_on_read: 2,
        ..BusFaults::default()
    });
    block_on(card.read_block(2, &mut buffer)).unwrap();
    assert_eq!(buffer, block_of(&image, 2));
    bench.set_faults(BusFaults {
        crc_errors_on_read: 3,
        ..BusFaults::default()
    });
    assert_eq!(
        block_on(card.read_block(2, &mut buffer)),
        Err(SdBusError::BadCrc)
    );
    // The card's status after a failed transfer says so; the next read must not take that for its own error.
    block_on(card.read_block(2, &mut buffer)).unwrap();
}

#[test]
fn a_read_that_times_out_and_a_block_past_the_end_are_errors() {
    let bench = BusBench::new(hello_image(), true);
    let mut card = card(&bench);
    let mut buffer = [0u8; BLOCK_SIZE];
    assert_eq!(
        block_on(card.read_block(1024, &mut buffer)),
        Err(SdBusError::OutOfRange)
    );
    let reads = bench.reads();
    // The card reports 1024 blocks and holds 512: the card's own refusal is the same error.
    assert_eq!(
        block_on(card.read_block(600, &mut buffer)),
        Err(SdBusError::OutOfRange)
    );
    assert_eq!(bench.reads(), reads);
    bench.set_faults(BusFaults {
        reads_time_out: true,
        ..BusFaults::default()
    });
    assert_eq!(
        block_on(card.read_block(0, &mut buffer)),
        Err(SdBusError::Timeout)
    );
}

#[test]
fn a_card_pulled_out_times_out_and_the_host_brings_up_the_next_one() {
    let bench = BusBench::new(hello_image(), true);
    let mut card = card(&bench);
    bench.set_present(false);
    let mut buffer = [0u8; BLOCK_SIZE];
    assert_eq!(
        block_on(card.read_block(0, &mut buffer)),
        Err(SdBusError::Timeout)
    );
    bench.set_present(true);
    let mut card = block_on(SdBusCard::new(card.into_host(), SimDelay, RUN_HZ, true)).unwrap();
    block_on(card.read_block(0, &mut buffer)).unwrap();
    assert_eq!(bench.violations(), Vec::<String>::new());
}

#[cfg(feature = "write")]
mod write {
    use super::*;
    use sdmmc_async::BlockWrite;

    #[test]
    fn a_written_block_is_on_the_card_once_it_has_finished_programming() {
        for high_capacity in [true, false] {
            let bench = BusBench::new(hello_image(), high_capacity);
            let mut card = card(&bench);
            bench.set_faults(BusFaults {
                program_polls: 5,
                ..BusFaults::default()
            });
            let data = [0xa5u8; BLOCK_SIZE];
            block_on(card.write_block(7, &data)).unwrap();
            assert_eq!(block_of(&bench.image(), 7), data);
            assert_eq!(bench.writes(), 1);
            let polls = bench
                .commands()
                .iter()
                .filter(|index| **index == 13)
                .count();
            assert_eq!(polls, 6);
            assert_eq!(bench.violations(), Vec::<String>::new());
        }
    }

    #[test]
    fn a_card_that_stays_busy_times_out_and_one_that_reports_an_error_is_an_error() {
        let bench = BusBench::new(hello_image(), true);
        let mut card = card(&bench);
        let data = [0u8; BLOCK_SIZE];
        bench.set_faults(BusFaults {
            program_polls: u32::MAX,
            ..BusFaults::default()
        });
        assert_eq!(
            block_on(card.write_block(7, &data)),
            Err(SdBusError::Timeout)
        );
        let write_protected = 1 << 26;
        bench.set_faults(BusFaults {
            write_error: write_protected,
            ..BusFaults::default()
        });
        assert!(matches!(
            block_on(card.write_block(7, &data)),
            Err(SdBusError::BadResponse(status)) if status & write_protected != 0
        ));
        assert_eq!(
            block_on(card.write_block(1024, &data)),
            Err(SdBusError::OutOfRange)
        );
    }
}
