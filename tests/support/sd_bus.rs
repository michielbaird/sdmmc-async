//! A card in SD bus mode behind a host controller, as `SdHost`: it follows the card's state machine and records every way
//! the driver breaks the protocol, so a test can assert there were none.

use std::cell::RefCell;
use std::format;
use std::rc::Rc;
use std::string::String;
use std::vec::Vec;

use sdmmc_async::{HostFailure, ReplyKind, SdHost, BLOCK_SIZE};

/// The card-specific data of a standard-capacity card of `blocks` blocks (a multiple of four).
fn csd_v1(blocks: u32) -> [u8; 16] {
    let c_size = (blocks.max(4) / 4).saturating_sub(1);
    let mut csd = [0u8; 16];
    csd[5] = 9;
    csd[6] = ((c_size >> 10) & 0x03) as u8;
    csd[7] = (c_size >> 2) as u8;
    csd[8] = ((c_size & 0x03) << 6) as u8;
    csd
}

/// The card-specific data of a high-capacity card of `blocks` blocks (a multiple of 1024).
fn csd_v2(blocks: u32) -> [u8; 16] {
    let c_size = (blocks / 1024).saturating_sub(1);
    let mut csd = [0u8; 16];
    csd[0] = 0x40;
    csd[5] = 9;
    csd[7] = ((c_size >> 16) & 0x3f) as u8;
    csd[8] = (c_size >> 8) as u8;
    csd[9] = c_size as u8;
    csd
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Ready,
    Identification,
    StandBy,
    Transfer,
}

impl State {
    fn bits(self) -> u32 {
        (match self {
            State::Idle => 0,
            State::Ready => 1,
            State::Identification => 2,
            State::StandBy => 3,
            State::Transfer => 4,
        }) << 9
    }
}

const ADDRESS: u32 = 0x1234;
const ILLEGAL_COMMAND: u32 = 1 << 22;
const COM_CRC_ERROR: u32 = 1 << 23;
const OUT_OF_RANGE: u32 = 1 << 31;
const APP_CMD: u32 = 1 << 5;
const READY_FOR_DATA: u32 = 1 << 8;
const PROGRAMMING: u32 = 7 << 9;

#[derive(Clone, Copy, Debug, Default)]
pub struct BusFaults {
    /// This many data reads fail their CRC before one goes through.
    pub crc_errors_on_read: usize,
    /// Every data read times out.
    pub reads_time_out: bool,
    /// The card answers this many times that it is still powering up (more than the driver asks: it never is).
    pub power_up_polls: u32,
    /// The card publishes address zero this many times before a real one.
    pub zero_addresses: u32,
    /// The card stays busy for this many status polls after a write.
    pub program_polls: u32,
    /// The card's status after a write carries this error (a write-protect violation, for example).
    pub write_error: u32,
}

pub struct BusCard {
    image: Vec<u8>,
    high_capacity: bool,
    version_2: bool,
    present: bool,
    state: State,
    address: u32,
    app_command: bool,
    card_wide: bool,
    host_wide: bool,
    clock_hz: u32,
    previous_error: u32,
    programming: u32,
    pub faults: BusFaults,
    pub violations: Vec<String>,
    pub reads: usize,
    pub writes: usize,
    pub commands: Vec<u8>,
}

impl BusCard {
    fn status(&mut self) -> u32 {
        let state = if self.programming > 0 {
            PROGRAMMING
        } else {
            self.state.bits() | READY_FOR_DATA
        };
        state | core::mem::take(&mut self.previous_error)
    }

    fn violation(&mut self, text: String) {
        self.violations.push(text);
    }

    fn named(&self, argument: u32) -> bool {
        argument >> 16 == self.address && argument & 0xffff == 0
    }

    fn csd(&self) -> [u32; 4] {
        let blocks = (self.image.len() / BLOCK_SIZE) as u32;
        let bytes = if self.high_capacity {
            csd_v2(blocks.max(1024))
        } else {
            csd_v1(blocks)
        };
        core::array::from_fn(|word| u32::from_be_bytes(bytes[word * 4..][..4].try_into().unwrap()))
    }

    fn command(
        &mut self,
        index: u8,
        argument: u32,
        reply: ReplyKind,
    ) -> Result<[u32; 4], HostFailure<()>> {
        if !self.present {
            return Err(HostFailure::Timeout);
        }
        self.commands.push(index);
        if self.state != State::StandBy && self.state != State::Transfer && self.clock_hz > 400_000
        {
            self.violation(format!(
                "CMD{index} at {} Hz before the card has an address",
                self.clock_hz
            ));
        }
        let app_command = core::mem::take(&mut self.app_command);
        let expect = |card: &mut BusCard, kind: ReplyKind| {
            if reply != kind {
                card.violation(format!(
                    "CMD{index} asked for {reply:?}, the card sends {kind:?}"
                ));
            }
        };
        let short = |value: u32| Ok([value, 0, 0, 0]);
        match (index, app_command, self.state) {
            (0, _, _) => {
                expect(self, ReplyKind::None);
                self.state = State::Idle;
                self.address = 0;
                self.card_wide = false;
                short(0)
            }
            (8, _, State::Idle) if self.version_2 => {
                expect(self, ReplyKind::Short);
                short(argument & 0xfff)
            }
            (55, _, _) if self.named(argument) => {
                expect(self, ReplyKind::Short);
                self.app_command = true;
                let status = self.status();
                short(status | APP_CMD)
            }
            (41, true, State::Idle | State::Ready) => {
                expect(self, ReplyKind::ShortNoCrc);
                let accepted = !self.high_capacity || argument & (1 << 30) != 0;
                if self.faults.power_up_polls > 0 || !accepted {
                    self.faults.power_up_polls = self.faults.power_up_polls.saturating_sub(1);
                    return short(0x00ff_8000);
                }
                self.state = State::Ready;
                short(0x80ff_8000 | if self.high_capacity { 1 << 30 } else { 0 })
            }
            (2, _, State::Ready) => {
                expect(self, ReplyKind::Long);
                self.state = State::Identification;
                Ok([0x0353_4453, 0x4431_3647, 0x8012_3456, 0x7801_4a01])
            }
            (3, _, State::Identification | State::StandBy) => {
                expect(self, ReplyKind::Short);
                self.state = State::StandBy;
                if self.faults.zero_addresses > 0 {
                    self.faults.zero_addresses -= 1;
                    self.address = 0;
                } else {
                    self.address = ADDRESS;
                }
                short(self.address << 16 | State::Identification.bits())
            }
            (9, _, State::StandBy) if self.named(argument) => {
                expect(self, ReplyKind::Long);
                Ok(self.csd())
            }
            (7, _, State::StandBy) if self.named(argument) => {
                expect(self, ReplyKind::ShortBusy);
                let status = self.status();
                self.state = State::Transfer;
                short(status)
            }
            (16, _, State::Transfer) if argument == BLOCK_SIZE as u32 => {
                expect(self, ReplyKind::Short);
                let status = self.status();
                short(status)
            }
            (6, true, State::Transfer) => {
                expect(self, ReplyKind::Short);
                self.card_wide = argument == 2;
                let status = self.status();
                short(status)
            }
            (13, _, State::StandBy | State::Transfer) if self.named(argument) => {
                expect(self, ReplyKind::Short);
                let status = self.status();
                self.programming = self.programming.saturating_sub(1);
                short(status)
            }
            _ => {
                self.previous_error |= ILLEGAL_COMMAND;
                Err(HostFailure::Timeout)
            }
        }
    }

    /// The offset of the block a data command addresses, or the status that refuses it.
    fn data_offset(&mut self, index: u8, argument: u32) -> Result<usize, HostFailure<()>> {
        if !self.present {
            return Err(HostFailure::Timeout);
        }
        self.commands.push(index);
        if self.state != State::Transfer {
            self.previous_error |= ILLEGAL_COMMAND;
            self.violation(format!("CMD{index} on a card that is not selected"));
            return Err(HostFailure::Timeout);
        }
        if self.card_wide != self.host_wide {
            self.violation(format!(
                "CMD{index} with the host and the card on different numbers of data lines"
            ));
            self.previous_error |= COM_CRC_ERROR;
            return Err(HostFailure::Crc);
        }
        let offset = if self.high_capacity {
            argument as usize * BLOCK_SIZE
        } else {
            if !(argument as usize).is_multiple_of(BLOCK_SIZE) {
                self.violation(format!(
                    "CMD{index} at byte {argument}, which is not the start of a block"
                ));
            }
            argument as usize
        };
        Ok(offset)
    }

    fn read(
        &mut self,
        index: u8,
        argument: u32,
        buffer: &mut [u8],
    ) -> Result<u32, HostFailure<()>> {
        let offset = self.data_offset(index, argument)?;
        if index != 17 || buffer.len() != BLOCK_SIZE {
            self.violation(format!("a read of {} bytes with CMD{index}", buffer.len()));
            return Err(HostFailure::Timeout);
        }
        if self.faults.reads_time_out {
            return Err(HostFailure::Timeout);
        }
        if self.faults.crc_errors_on_read > 0 {
            self.faults.crc_errors_on_read -= 1;
            self.previous_error |= COM_CRC_ERROR;
            return Err(HostFailure::Crc);
        }
        let status = self.status();
        match self.image.get(offset..offset + BLOCK_SIZE) {
            Some(block) => {
                buffer.copy_from_slice(block);
                self.reads += 1;
                Ok(status)
            }
            None => Ok(status | OUT_OF_RANGE),
        }
    }

    fn write(
        &mut self,
        index: u8,
        argument: u32,
        data: &[u8; BLOCK_SIZE],
    ) -> Result<u32, HostFailure<()>> {
        let offset = self.data_offset(index, argument)?;
        if index != 24 {
            self.violation(format!("a write with CMD{index}"));
            return Err(HostFailure::Timeout);
        }
        let status = self.status();
        match self.image.get_mut(offset..offset + BLOCK_SIZE) {
            Some(block) => {
                block.copy_from_slice(data);
                self.writes += 1;
                self.programming = self.faults.program_polls;
                self.previous_error |= self.faults.write_error;
                Ok(status)
            }
            None => Ok(status | OUT_OF_RANGE),
        }
    }
}

/// The host controller the driver is given: a handle on the bench's card.
pub struct SimHost {
    card: Rc<RefCell<BusCard>>,
}

impl SdHost for SimHost {
    type Error = ();

    fn set_clock(&mut self, hz: u32) {
        self.card.borrow_mut().clock_hz = hz;
    }

    fn set_wide(&mut self, wide: bool) {
        self.card.borrow_mut().host_wide = wide;
    }

    async fn command(
        &mut self,
        index: u8,
        argument: u32,
        reply: ReplyKind,
    ) -> Result<[u32; 4], HostFailure<()>> {
        self.card.borrow_mut().command(index, argument, reply)
    }

    async fn read(
        &mut self,
        index: u8,
        argument: u32,
        buffer: &mut [u8],
    ) -> Result<u32, HostFailure<()>> {
        self.card.borrow_mut().read(index, argument, buffer)
    }

    #[cfg(feature = "write")]
    async fn write(
        &mut self,
        index: u8,
        argument: u32,
        data: &[u8; BLOCK_SIZE],
    ) -> Result<u32, HostFailure<()>> {
        self.card.borrow_mut().write(index, argument, data)
    }
}

pub struct BusBench {
    card: Rc<RefCell<BusCard>>,
}

impl BusBench {
    /// A version 2 card holding `image`, in its slot.
    pub fn new(image: Vec<u8>, high_capacity: bool) -> Self {
        Self {
            card: Rc::new(RefCell::new(BusCard {
                image,
                high_capacity,
                version_2: true,
                present: true,
                state: State::Idle,
                address: 0,
                app_command: false,
                card_wide: false,
                host_wide: false,
                clock_hz: 0,
                previous_error: 0,
                programming: 0,
                faults: BusFaults::default(),
                violations: Vec::new(),
                reads: 0,
                writes: 0,
                commands: Vec::new(),
            })),
        }
    }

    pub fn host(&self) -> SimHost {
        SimHost {
            card: self.card.clone(),
        }
    }

    pub fn set_faults(&self, faults: BusFaults) {
        self.card.borrow_mut().faults = faults;
    }

    /// A card from before version 2 of the specification: it does not know CMD8.
    pub fn set_legacy(&self) {
        self.card.borrow_mut().version_2 = false;
    }

    pub fn set_present(&self, present: bool) {
        let mut card = self.card.borrow_mut();
        card.present = present;
        card.state = State::Idle;
    }

    pub fn violations(&self) -> Vec<String> {
        self.card.borrow().violations.clone()
    }

    pub fn reads(&self) -> usize {
        self.card.borrow().reads
    }

    pub fn writes(&self) -> usize {
        self.card.borrow().writes
    }

    pub fn commands(&self) -> Vec<u8> {
        self.card.borrow().commands.clone()
    }

    pub fn clock_hz(&self) -> u32 {
        self.card.borrow().clock_hz
    }

    pub fn wide(&self) -> (bool, bool) {
        let card = self.card.borrow();
        (card.host_wide, card.card_wide)
    }

    pub fn image(&self) -> Vec<u8> {
        self.card.borrow().image.clone()
    }
}
