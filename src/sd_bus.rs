use embedded_hal_async::delay::DelayNs;

use crate::spi::blocks_from_csd;
use crate::{BlockDevice, BLOCK_SIZE};

/// The reply a command gets on the command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyKind {
    /// No reply (CMD0).
    None,
    /// 48 bits with a CRC (R1, R6, R7).
    Short,
    /// R1b: a short reply, after which the card may hold data line 0 low while it is busy. The host returns once the line
    /// is released.
    ShortBusy,
    /// 48 bits whose CRC field is not a CRC (R3, the operating conditions).
    ShortNoCrc,
    /// 136 bits (R2: the card's identification or its specific data).
    Long,
}

/// How a host controller reports a command or a data block that did not go through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFailure<E> {
    /// The controller itself failed.
    Host(E),
    /// No reply, or no data, in time.
    Timeout,
    /// A reply or a data block failed its CRC.
    Crc,
}

/// A host controller for a card in SD bus mode (SDIO, SDMMC): the command line and one or four data lines. It moves bits
/// and checks CRCs; `SdBusCard` decides which commands to send.
///
/// A reply is returned as four words. A short reply's 32 bits are in word 0. A long reply's 128 bits are in all four,
/// the most significant word first, with the reply's own CRC and end bit as its last byte: what the response registers of
/// the common controllers hold.
pub trait SdHost {
    /// The controller's own error.
    type Error;

    /// Sets the card clock to `hz` or the nearest rate below it.
    fn set_clock(&mut self, hz: u32);

    /// Uses four data lines (`true`) or one.
    fn set_wide(&mut self, wide: bool);

    /// Sends a command and waits for its reply.
    async fn command(
        &mut self,
        index: u8,
        argument: u32,
        reply: ReplyKind,
    ) -> Result<[u32; 4], HostFailure<Self::Error>>;

    /// Sends a command with a short checked reply, and reads the data the card then sends into `buffer`, as one block of
    /// `buffer.len()` bytes. Returns the reply.
    async fn read(
        &mut self,
        index: u8,
        argument: u32,
        buffer: &mut [u8],
    ) -> Result<u32, HostFailure<Self::Error>>;

    /// Sends a command with a short checked reply, then `data` as one block, and waits for the card to accept it
    /// (its CRC status). Returns the reply. The card may still be busy programming when this returns.
    #[cfg(feature = "write")]
    async fn write(
        &mut self,
        index: u8,
        argument: u32,
        data: &[u8; BLOCK_SIZE],
    ) -> Result<u32, HostFailure<Self::Error>>;
}

/// What can go wrong talking to a card in SD bus mode. `E` is the host controller's own error.
///
/// New variants may be added in a minor release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SdBusError<E> {
    /// The host controller failed.
    Host(E),
    /// The card did not answer in time (none fitted, or removed), or stayed busy.
    Timeout,
    /// A reply or data block failed its CRC, even after repeating the read.
    BadCrc,
    /// The card's status reported an error: the status word.
    BadResponse(u32),
    /// The card cannot be used: not an SD memory card, no common voltage, or its capacity is not readable.
    UnsupportedCard,
    /// A block number past the end of the card.
    OutOfRange,
}

impl<E> From<HostFailure<E>> for SdBusError<E> {
    fn from(failure: HostFailure<E>) -> Self {
        match failure {
            HostFailure::Host(error) => SdBusError::Host(error),
            HostFailure::Timeout => SdBusError::Timeout,
            HostFailure::Crc => SdBusError::BadCrc,
        }
    }
}

/// A card is identified at 400 kHz or less, and runs at up to 25 MHz without the high-speed switch, which this driver
/// does not make.
const IDENTIFY_HZ: u32 = 400_000;
const DEFAULT_SPEED_HZ: u32 = 25_000_000;

/// The card may take a second to power up; it is asked every 10 ms for two.
const POWER_UP_POLLS: u32 = 200;
const POWER_UP_POLL_MS: u32 = 10;

/// A data block that fails its CRC is read again this many times.
const READ_RETRIES: usize = 2;

/// 2.7 to 3.6 V, and the bit by which the host says it can address a high-capacity card, which the card repeats.
const VOLTAGE_WINDOW: u32 = 0x00ff_8000;
const HIGH_CAPACITY: u32 = 1 << 30;
const POWERED_UP: u32 = 1 << 31;
/// CMD8's argument: 2.7 to 3.6 V and a pattern the card echoes.
const INTERFACE_CONDITION: u32 = 0x1aa;

/// The bits of a card status (R1) that are errors.
const STATUS_ERRORS: u32 = 0xfdf9_8008;
/// The two that describe the command before this one: set after a command the card did not know or could not check.
const PREVIOUS_COMMAND_ERRORS: u32 = (1 << 23) | (1 << 22);
const OUT_OF_RANGE: u32 = (1 << 31) | (1 << 30);
/// The error bits of CMD3's reply, which carries a shortened status.
const PUBLISHED_ERRORS: u32 = 0xe000;
#[cfg(feature = "write")]
const READY_FOR_DATA: u32 = 1 << 8;
#[cfg(feature = "write")]
const STATE_TRANSFER: u32 = 4;

/// The SD spec allows a card 250 ms to program a block (500 ms for SDXC); the card is asked every millisecond.
#[cfg(feature = "write")]
const PROGRAM_POLLS: u32 = 1_000;

/// An SD card on a host controller's command and data lines (SD bus mode), as a block device. It works with SDSC, SDHC
/// and SDXC cards at the default speed (up to 25 MHz).
pub struct SdBusCard<H, D> {
    host: H,
    delay: D,
    address: u32,
    high_capacity: bool,
    blocks: u32,
    previous_failed: bool,
}

impl<H, D> SdBusCard<H, D>
where
    H: SdHost,
    D: DelayNs,
{
    /// Brings the card up: resets it, negotiates the voltage and SDHC/SDXC, gives it an address, reads its size, selects
    /// it, and moves to four data lines (`wide`) and to `clock_hz` (capped at 25 MHz). The card must have been powered for
    /// a millisecond and clocked for 74 cycles, which a host controller does when its clock is enabled.
    pub async fn new(
        host: H,
        delay: D,
        clock_hz: u32,
        wide: bool,
    ) -> Result<Self, SdBusError<H::Error>> {
        Self::init(host, delay, clock_hz, wide)
            .await
            .map_err(|(_, error)| error)
    }

    /// `new`, giving the host back when the card does not come up (none fitted, a bad card), so the caller can try again.
    #[allow(clippy::type_complexity)]
    pub async fn init(
        host: H,
        delay: D,
        clock_hz: u32,
        wide: bool,
    ) -> Result<Self, (H, SdBusError<H::Error>)> {
        let mut card = Self {
            host,
            delay,
            address: 0,
            high_capacity: false,
            blocks: 0,
            previous_failed: false,
        };
        match card.initialise(clock_hz, wide).await {
            Ok(()) => Ok(card),
            Err(error) => Err((card.host, error)),
        }
    }

    /// Gives the host back, for another card.
    pub fn into_host(self) -> H {
        self.host
    }

    /// The number of 512-byte blocks the card holds.
    pub fn blocks(&self) -> u32 {
        self.blocks
    }

    /// Whether the card is SDHC or SDXC (addressed by block) and not SDSC (addressed by byte).
    pub fn is_high_capacity(&self) -> bool {
        self.high_capacity
    }

    /// The host, for example to change its clock.
    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    async fn initialise(&mut self, clock_hz: u32, wide: bool) -> Result<(), SdBusError<H::Error>> {
        self.host.set_wide(false);
        self.host.set_clock(IDENTIFY_HZ);
        self.send(0, 0, ReplyKind::None).await?;
        let version_2 = match self.send(8, INTERFACE_CONDITION, ReplyKind::Short).await {
            Ok(reply) if reply[0] & 0xfff == INTERFACE_CONDITION => true,
            Ok(_) => return Err(SdBusError::UnsupportedCard),
            // A card older than version 2 does not know the command.
            Err(SdBusError::Timeout) => false,
            Err(error) => return Err(error),
        };
        let conditions = self.power_up(version_2).await?;
        if conditions & VOLTAGE_WINDOW == 0 {
            return Err(SdBusError::UnsupportedCard);
        }
        self.high_capacity = conditions & HIGH_CAPACITY != 0;
        self.send(2, 0, ReplyKind::Long).await?;
        self.address = self.published_address().await?;
        let csd = self.send(9, self.address, ReplyKind::Long).await?;
        let mut bytes = [0u8; 16];
        for (chunk, word) in bytes.chunks_exact_mut(4).zip(csd) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        self.blocks = blocks_from_csd(&bytes).ok_or(SdBusError::UnsupportedCard)?;
        self.status_command(7, self.address, ReplyKind::ShortBusy)
            .await?;
        if !self.high_capacity {
            self.status_command(16, BLOCK_SIZE as u32, ReplyKind::Short)
                .await?;
        }
        if wide {
            self.status_command(55, self.address, ReplyKind::Short)
                .await?;
            self.status_command(6, 2, ReplyKind::Short).await?;
            self.host.set_wide(true);
        }
        self.host.set_clock(clock_hz.min(DEFAULT_SPEED_HZ));
        Ok(())
    }

    /// Asks the card to power up until it says it has: its operating conditions.
    async fn power_up(&mut self, version_2: bool) -> Result<u32, SdBusError<H::Error>> {
        let argument = VOLTAGE_WINDOW | if version_2 { HIGH_CAPACITY } else { 0 };
        for _ in 0..POWER_UP_POLLS {
            self.status_command(55, 0, ReplyKind::Short).await?;
            let conditions = self.send(41, argument, ReplyKind::ShortNoCrc).await?[0];
            if conditions & POWERED_UP != 0 {
                return Ok(conditions);
            }
            self.delay.delay_ms(POWER_UP_POLL_MS).await;
        }
        Err(SdBusError::Timeout)
    }

    /// The address the card publishes, as the argument that names the card. A card may publish zero, which names no
    /// card; it is asked again.
    async fn published_address(&mut self) -> Result<u32, SdBusError<H::Error>> {
        for _ in 0..2 {
            let reply = self.send(3, 0, ReplyKind::Short).await?[0];
            if reply & PUBLISHED_ERRORS != 0 {
                return Err(SdBusError::BadResponse(reply));
            }
            if reply >> 16 != 0 {
                return Ok(reply & 0xffff_0000);
            }
        }
        Err(SdBusError::UnsupportedCard)
    }

    async fn send(
        &mut self,
        index: u8,
        argument: u32,
        reply: ReplyKind,
    ) -> Result<[u32; 4], SdBusError<H::Error>> {
        let result = self.host.command(index, argument, reply).await;
        if result.is_err() {
            self.previous_failed = true;
        }
        Ok(result?)
    }

    /// A command whose reply is the card's status: an error bit in it is an error.
    async fn status_command(
        &mut self,
        index: u8,
        argument: u32,
        reply: ReplyKind,
    ) -> Result<u32, SdBusError<H::Error>> {
        let status = self.send(index, argument, reply).await?[0];
        self.checked(status)
    }

    fn checked(&mut self, status: u32) -> Result<u32, SdBusError<H::Error>> {
        let ignored = if core::mem::take(&mut self.previous_failed) {
            PREVIOUS_COMMAND_ERRORS
        } else {
            0
        };
        match status & STATUS_ERRORS & !ignored {
            0 => Ok(status),
            errors if errors & OUT_OF_RANGE != 0 => Err(SdBusError::OutOfRange),
            _ => Err(SdBusError::BadResponse(status)),
        }
    }

    /// A block's address as the card takes it: its number on a high-capacity card, its byte offset on the others.
    fn data_address(&self, block: u32) -> Result<u32, SdBusError<H::Error>> {
        if block >= self.blocks {
            return Err(SdBusError::OutOfRange);
        }
        if self.high_capacity {
            Ok(block)
        } else {
            block
                .checked_mul(BLOCK_SIZE as u32)
                .ok_or(SdBusError::OutOfRange)
        }
    }

    async fn read_block_inner(
        &mut self,
        block: u32,
        buffer: &mut [u8; BLOCK_SIZE],
    ) -> Result<(), SdBusError<H::Error>> {
        let address = self.data_address(block)?;
        let mut attempt = 0;
        loop {
            match self.host.read(17, address, buffer).await {
                Ok(status) => {
                    self.checked(status)?;
                    return Ok(());
                }
                Err(HostFailure::Crc) if attempt < READ_RETRIES => {
                    self.previous_failed = true;
                    attempt += 1;
                }
                Err(failure) => {
                    self.previous_failed = true;
                    return Err(failure.into());
                }
            }
        }
    }

    #[cfg(feature = "write")]
    async fn write_block_inner(
        &mut self,
        block: u32,
        buffer: &[u8; BLOCK_SIZE],
    ) -> Result<(), SdBusError<H::Error>> {
        let address = self.data_address(block)?;
        match self.host.write(24, address, buffer).await {
            Ok(status) => self.checked(status)?,
            Err(failure) => {
                self.previous_failed = true;
                return Err(failure.into());
            }
        };
        for _ in 0..PROGRAM_POLLS {
            let status = self
                .status_command(13, self.address, ReplyKind::Short)
                .await?;
            if status & READY_FOR_DATA != 0 && (status >> 9) & 0xf == STATE_TRANSFER {
                return Ok(());
            }
            self.delay.delay_ms(1).await;
        }
        Err(SdBusError::Timeout)
    }
}

impl<H, D> BlockDevice for SdBusCard<H, D>
where
    H: SdHost,
    D: DelayNs,
{
    type Error = SdBusError<H::Error>;

    async fn read_block(
        &mut self,
        block: u32,
        buffer: &mut [u8; BLOCK_SIZE],
    ) -> Result<(), Self::Error> {
        self.read_block_inner(block, buffer).await
    }

    async fn num_blocks(&mut self) -> Result<u32, Self::Error> {
        Ok(self.blocks)
    }
}

#[cfg(feature = "write")]
impl<H, D> crate::BlockWrite for SdBusCard<H, D>
where
    H: SdHost,
    D: DelayNs,
{
    async fn write_block(
        &mut self,
        block: u32,
        buffer: &[u8; BLOCK_SIZE],
    ) -> Result<(), Self::Error> {
        self.write_block_inner(block, buffer).await
    }
}
