//! A card that keeps sending its block after chip select rises, less a few bytes (from a report against 0.3.0).
use core::{
    cell::RefCell,
    convert::Infallible,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};
use embedded_hal_async::{
    delay::DelayNs,
    spi::{ErrorType, Operation, SpiDevice},
};
use sdmmc_async::{crc16, BlockDevice, SpiSdCard, BLOCK_SIZE};
use std::{collections::VecDeque, rc::Rc};

#[derive(Default)]
struct Card {
    out: VecDeque<u8>,
    frame: Vec<u8>,
    /// Idle bytes before the data token: for the next reads, then for all others.
    next_gaps: VecDeque<usize>,
    gap: usize,
    /// Bytes of a block lost each time chip select rises.
    lost: usize,
    reads: u32,
}

fn sector(n: u32) -> [u8; BLOCK_SIZE] {
    core::array::from_fn(|i| (n as usize * 31 + i * 7 + 0x6a) as u8)
}

impl Card {
    fn block(&mut self, gap: usize, data: &[u8]) {
        self.out.extend(std::iter::repeat_n(0xff, gap));
        self.out.push_back(0xfe);
        self.out.extend(data);
        self.out.extend(crc16(data).to_be_bytes());
    }
    fn clock(&mut self, mosi: u8) -> u8 {
        let miso = self.out.pop_front().unwrap_or(0xff);
        if self.frame.is_empty() && mosi & 0xc0 != 0x40 {
            return miso;
        }
        self.frame.push(mosi);
        if self.frame.len() == 6 {
            let frame = std::mem::take(&mut self.frame);
            let argument = u32::from_be_bytes(frame[1..5].try_into().unwrap());
            // The response takes the place of one byte of a block still being sent.
            let old = self.out.len();
            let respond = |card: &mut Self, bytes: &[u8]| {
                if old == 0 {
                    card.out.push_back(0xff);
                    card.out.extend(bytes);
                } else {
                    card.out[1.min(old - 1)] = bytes[0];
                }
            };
            match frame[0] & 0x3f {
                0 | 55 => respond(self, &[1]),
                8 => respond(self, &[1, 0, 0, 1, 0xaa]),
                58 => respond(self, &[0, 0xc0, 0xff, 0x80, 0]),
                9 => {
                    respond(self, &[0]);
                    let mut csd = [0u8; 16];
                    csd[0] = 0x40;
                    csd[9] = 7;
                    self.block(2, &csd);
                }
                17 => {
                    respond(self, &[0]);
                    let gap = self.next_gaps.pop_front().unwrap_or(self.gap);
                    self.reads += 1;
                    self.block(gap, &sector(argument));
                }
                _ => respond(self, &[0]),
            }
        }
        miso
    }
    fn deselect(&mut self) {
        self.frame.clear();
        for _ in 0..self.lost {
            // Only a block on its way out loses bytes, not the idle time before it.
            if self.out.len() > 515 {
                break;
            }
            self.out.pop_front();
        }
    }
}

#[derive(Clone)]
struct Bus(Rc<RefCell<Card>>);
impl ErrorType for Bus {
    type Error = Infallible;
}
impl SpiDevice<u8> for Bus {
    async fn transaction(
        &mut self,
        operations: &mut [Operation<'_, u8>],
    ) -> Result<(), Infallible> {
        let mut card = self.0.borrow_mut();
        for operation in operations {
            match operation {
                Operation::Write(words) => words.iter().for_each(|word| {
                    card.clock(*word);
                }),
                Operation::TransferInPlace(words) => {
                    words.iter_mut().for_each(|word| *word = card.clock(*word))
                }
                _ => unreachable!(),
            }
        }
        card.deselect();
        Ok(())
    }
}
struct NoDelay;
impl DelayNs for NoDelay {
    async fn delay_ns(&mut self, _: u32) {}
}
fn block_on<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => unreachable!(),
    }
}

/// Commands used to read one block, and the result, when the card needs these gaps.
fn read(gaps: &[usize], lost: usize) -> (u32, Result<bool, sdmmc_async::SpiError<Infallible>>) {
    let bus = Bus(Rc::new(RefCell::new(Card {
        gap: 129,
        lost,
        ..Card::default()
    })));
    let mut card = block_on(SpiSdCard::new(bus.clone(), NoDelay)).unwrap();
    let mut data = [0; BLOCK_SIZE];
    block_on(card.read_block(1, &mut data)).unwrap();
    bus.0.borrow_mut().next_gaps = gaps.iter().copied().collect();
    let before = bus.0.borrow().reads;
    let result = block_on(card.read_block(2, &mut data)).map(|()| data == sector(2));
    let used = bus.0.borrow().reads - before;
    (used, result)
}

#[test]
fn a_block_that_never_comes_times_out() {
    // Longer than the poll budget (101 polls of four blocks) of all three attempts together, so no block arrives.
    let never = 1_000_000;
    assert_eq!(
        read(&[never, never, never], 0),
        (3, Err(sdmmc_async::SpiError::Timeout))
    );
}

#[test]
fn a_longer_gap_than_last_time_costs_one_command() {
    for lost in 0..4 {
        assert_eq!(
            read(&[900, 129, 129], lost),
            (1, Ok(true)),
            "{lost} bytes lost"
        );
    }
}

#[test]
fn two_slow_blocks_in_a_row_are_read() {
    for lost in 0..4 {
        assert_eq!(
            read(&[900, 129, 2700], lost).1,
            Ok(true),
            "{lost} bytes lost"
        );
    }
}

#[test]
fn a_late_block_is_read_wherever_chip_select_rises() {
    for lost in 0..4 {
        for gap in 0..5000 {
            let (commands, result) = read(&[gap, 129, 129], lost);
            assert_eq!(result, Ok(true), "gap {gap}, {lost} bytes lost");
            assert!(
                commands <= 2,
                "gap {gap}, {lost} bytes lost: {commands} commands"
            );
        }
    }
}

#[test]
fn a_block_as_late_again_on_the_repeat_is_read() {
    for lost in 0..4 {
        for gap in 0..=2048 {
            let (_, result) = read(&[gap, gap, gap], lost);
            assert_eq!(result, Ok(true), "gap {gap}, {lost} bytes lost");
        }
    }
}

#[test]
fn a_gap_that_swings_between_reads_does_not_cost_repeats() {
    let bus = Bus(Rc::new(RefCell::new(Card {
        gap: 129,
        lost: 1,
        ..Card::default()
    })));
    let mut card = block_on(SpiSdCard::new(bus.clone(), NoDelay)).unwrap();
    let mut data = [0; BLOCK_SIZE];
    // The first late block may cost a repeat; the window then covers it.
    for (index, gap) in [600, 129, 600, 129, 129, 600].into_iter().enumerate() {
        bus.0.borrow_mut().gap = gap;
        let before = bus.0.borrow().reads;
        block_on(card.read_block(index as u32, &mut data)).unwrap();
        assert_eq!(data, sector(index as u32));
        if index > 0 {
            assert_eq!(bus.0.borrow().reads - before, 1, "read {index}");
        }
    }
}
