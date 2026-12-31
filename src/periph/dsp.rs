//! Minimal SC6531E DSP shared-memory mailbox & boot-ack stub (`0x3000_0000..=0x3000_FFFF`).
//!
//! Cross-referenced from `/mnt/hdd/nokia105-emu/dsp.py` and `flash.bin` (`0x0000_0C20..0x0C54`):
//! - `0x3000_0000`: 16-bit ARM request/command word; `0x3000_0002` always reports `ACK_ALL` (`0x0007`).
//!   Writing `CMD_START` (`0x04 | 0x08`) sets `INT_BOOTED` (bit 2) in `0x8B00_0140` and raises IRQ 21.
//! - `0x3000_0FE0` / `0x3000_0FE4`: boot-ack mailbox polled by `flash.bin` at `0x0000_0C20`.
//!   Writing `3` to `0x3000_0FE0` immediately sets the `u16` at `0x3000_0FE4` to `1`.
//! - `0x8B00_0140`: DSP→ARM interrupt status (bit 2 = booted).
//! - `0x8B00_0160`: DSP→ARM interrupt clear (write-1-to-clear).

pub const DSP_SHM_SIZE: usize = 0x10000; // 64 KiB shared window
pub const DSP_SHM2_BASE: u32 = 0x3010_0000;
pub const OFF_SHARED_CMD: usize = 0x0000;
pub const OFF_SHARED_ACK: usize = 0x0002;
pub const OFF_SHM2_READY: usize = 0x0320;
pub const OFF_SHM2_RX_LEN: usize = 0x03F8;
pub const OFF_SHM2_TX_LEN: usize = 0x03FC;
pub const OFF_SHM2_TX_BUF: usize = 0x0400;
pub const OFF_SHM2_RX_BUF: usize = 0x05F4;
pub const OFF_BOOT_CMD: usize = 0x0FE0;
pub const OFF_BOOT_ACK: usize = 0x0FE4;

pub const CMD_START: u16 = 0x0004 | 0x0008;
pub const ACK_ALL: u16 = 0x0007;
pub const INT_BOOTED: u32 = 1 << 2;
pub const INT_IRQ_MASK: u32 = 0x0000_000C;
pub const INT_IPC_ARM_RX_ACK: u32 = 1 << 12;
pub const INT_IPC_ARM_TX_DOORBELL: u32 = 1 << 13;
pub const INT_IPC_CP_RX_READY: u32 = 1 << 14;
pub const INT_IPC_CP_TX_ACK: u32 = 1 << 15;
/// DSP→ARM interrupt line on `INTC0`.
pub const DSP_IRQ_LINE: u32 = 21;
/// IPC CP→ARM RX-ready line on `INTC0`.
pub const IPC_RX_IRQ_LINE: u32 = 29;
/// IPC CP→ARM TX-ack line on `INTC0`.
pub const IPC_TX_ACK_IRQ_LINE: u32 = 30;

#[derive(Clone, Debug)]
pub struct Dsp {
    shm: Vec<u8>,
    shm2: Vec<u8>,
    shm2_ack_pending: bool,
    pub int_sts: u32,
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    pub fn new() -> Self {
        let mut shm = vec![0u8; DSP_SHM_SIZE];
        shm[OFF_SHARED_ACK..OFF_SHARED_ACK + 2].copy_from_slice(&ACK_ALL.to_le_bytes());
        Self {
            shm,
            shm2: vec![0u8; DSP_SHM_SIZE],
            shm2_ack_pending: false,
            int_sts: 0,
        }
    }

    /// Arm the secondary shared-memory (`0x3010_0320`) ready handshake after
    /// `AON_APB` (`0x8B00_2068`) clears reset bit 26.
    pub fn release_shm2(&mut self) {
        self.shm2_ack_pending = true;
    }

    pub fn read_shm2_8(&mut self, offset: usize) -> u8 {
        if offset == OFF_SHM2_READY && self.shm2_ack_pending {
            self.shm2_ack_pending = false;
            self.shm2[OFF_SHM2_READY] = 1;
            return 1;
        }
        self.shm2.get(offset).copied().unwrap_or(0)
    }

    pub fn read_shm2_16(&mut self, offset: usize) -> u16 {
        let lo = self.read_shm2_8(offset) as u16;
        let hi = self.read_shm2_8(offset + 1) as u16;
        lo | (hi << 8)
    }

    pub fn read_shm2_32(&mut self, offset: usize) -> u32 {
        let lo = self.read_shm2_16(offset) as u32;
        let hi = self.read_shm2_16(offset + 2) as u32;
        lo | (hi << 16)
    }

    pub fn write_shm2_8(&mut self, offset: usize, val: u8) {
        if offset < self.shm2.len() {
            self.shm2[offset] = val;
        }
    }

    pub fn write_shm2_16(&mut self, offset: usize, val: u16) {
        if offset + 2 <= self.shm2.len() {
            self.shm2[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
        }
    }

    pub fn write_shm2_32(&mut self, offset: usize, val: u32) {
        if offset + 4 <= self.shm2.len() {
            self.shm2[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
        }
    }

    #[inline]
    pub const fn irq_asserted(&self) -> bool {
        (self.int_sts & INT_IRQ_MASK) != 0
    }

    #[inline]
    pub const fn ipc_rx_irq_asserted(&self) -> bool {
        (self.int_sts & INT_IPC_CP_RX_READY) != 0
    }

    #[inline]
    pub const fn ipc_tx_ack_irq_asserted(&self) -> bool {
        (self.int_sts & INT_IPC_CP_TX_ACK) != 0
    }

    /// Handle writes to `0x8B00_0140`:
    /// - bit 13 (`ARM_TX_DOORBELL`): acknowledges outgoing TX via bit 15 (`CP_TX_ACK`, `INTC0` bit 30),
    ///   and for BT/CP2 HCI commands (`0x01, op_lo, op_hi, ...`) at `0x3010_0400`, posts a standard
    ///   HCI Command Complete reply (`0x04, 0x0E, 0x04, 0x01, op_lo, op_hi, 0x00`) to `0x3010_05F4`
    ///   (length at `0x3010_03F8`) and asserts bit 14 (`CP_RX_READY`, `INTC0` bit 29).
    /// - bit 12 (`ARM_RX_ACK`): clears `0x3010_03F8` once ARM finishes consuming the RX buffer.
    pub fn write_int_set(&mut self, val: u32) {
        if (val & INT_IPC_ARM_RX_ACK) != 0 {
            self.write_shm2_32(OFF_SHM2_RX_LEN, 0);
        }
        if (val & INT_IPC_ARM_TX_DOORBELL) != 0 {
            self.int_sts |= INT_IPC_CP_TX_ACK;
            let tx_len = self.read_shm2_32_raw(OFF_SHM2_TX_LEN) as usize;
            if tx_len >= 4
                && OFF_SHM2_TX_BUF + tx_len <= self.shm2.len()
                && self.shm2[OFF_SHM2_TX_BUF] == 0x01
            {
                let op_lo = self.shm2[OFF_SHM2_TX_BUF + 1];
                let op_hi = self.shm2[OFF_SHM2_TX_BUF + 2];
                let opcode = u16::from_le_bytes([op_lo, op_hi]);
                if opcode == 0xFCA1 && tx_len >= 7 {
                    let b0 = self.shm2[OFF_SHM2_TX_BUF + 5];
                    let b1 = self.shm2[OFF_SHM2_TX_BUF + 6];
                    let evt = [0x04u8, 0x0E, 0x06, 0x01, op_lo, op_hi, 0x00, b0, b1];
                    self.shm2[OFF_SHM2_RX_BUF..OFF_SHM2_RX_BUF + evt.len()].copy_from_slice(&evt);
                    self.write_shm2_32(OFF_SHM2_RX_LEN, evt.len() as u32);
                } else {
                    let evt = [0x04u8, 0x0E, 0x04, 0x01, op_lo, op_hi, 0x00];
                    self.shm2[OFF_SHM2_RX_BUF..OFF_SHM2_RX_BUF + evt.len()].copy_from_slice(&evt);
                    self.write_shm2_32(OFF_SHM2_RX_LEN, evt.len() as u32);
                }
                self.int_sts |= INT_IPC_CP_RX_READY;
            }
        }
    }

    #[inline]
    fn read_shm2_32_raw(&self, offset: usize) -> u32 {
        if offset + 4 <= self.shm2.len() {
            u32::from_le_bytes([
                self.shm2[offset],
                self.shm2[offset + 1],
                self.shm2[offset + 2],
                self.shm2[offset + 3],
            ])
        } else {
            0
        }
    }

    pub fn read8(&self, offset: usize) -> u8 {
        if offset == OFF_SHARED_ACK {
            return ACK_ALL as u8;
        }
        if offset == OFF_SHARED_ACK + 1 {
            return (ACK_ALL >> 8) as u8;
        }
        self.shm.get(offset).copied().unwrap_or(0)
    }

    pub fn read16(&self, offset: usize) -> u16 {
        let lo = self.read8(offset) as u16;
        let hi = self.read8(offset + 1) as u16;
        lo | (hi << 8)
    }

    pub fn read32(&self, offset: usize) -> u32 {
        let lo = self.read16(offset) as u32;
        let hi = self.read16(offset + 2) as u32;
        lo | (hi << 16)
    }

    pub fn write8(&mut self, offset: usize, val: u8) {
        if offset < self.shm.len() {
            self.shm[offset] = val;
        }
    }

    pub fn write16(&mut self, offset: usize, val: u16) {
        if offset + 2 <= self.shm.len() {
            self.shm[offset..offset + 2].copy_from_slice(&val.to_le_bytes());
        }
        if offset == OFF_SHARED_CMD && (val & CMD_START) != 0 {
            self.int_sts |= INT_BOOTED;
        } else if offset == OFF_BOOT_CMD && val == 3 {
            self.shm[OFF_BOOT_ACK..OFF_BOOT_ACK + 2].copy_from_slice(&1u16.to_le_bytes());
        }
    }

    pub fn write32(&mut self, offset: usize, val: u32) {
        self.write16(offset, val as u16);
        self.write16(offset + 2, (val >> 16) as u16);
    }

    pub fn read_int_sts(&self) -> u32 {
        self.int_sts
    }

    /// Handle writes to `0x8B00_0160`:
    /// - Clears asserted DSP/CP→ARM status bits (W1C: DSP bits 2/3, CP RX bit 14, CP TX-ack bit 15).
    /// - Dispatches ARM→CP IPC doorbell bits 12 (`ARM_RX_ACK`) and 13 (`ARM_TX_DOORBELL`),
    ///   except never re-asserts `CP_TX_ACK` / re-sends HCI replies when bit 15 is cleared
    ///   in the same write.
    pub fn write_int_clr(&mut self, val: u32) {
        self.int_sts &= !(val & !(INT_IPC_ARM_RX_ACK | INT_IPC_ARM_TX_DOORBELL));
        let mut forward = val & INT_IPC_ARM_RX_ACK;
        if (val & INT_IPC_ARM_TX_DOORBELL) != 0 && (val & INT_IPC_CP_TX_ACK) == 0 {
            forward |= INT_IPC_ARM_TX_DOORBELL;
        }
        if forward != 0 {
            self.write_int_set(forward);
        }
    }
}
