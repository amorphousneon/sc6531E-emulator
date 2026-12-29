//! Spreadtrum SC6531E SDIO0 controller (`0x2070_0000..=0x2070_0FFF`).
//!
//! M3 Part 2 adds full SDMA single/multi-block read/write (`CMD17`, `CMD18`,
//! `CMD24`, `CMD25`), `CMD12`/`CMD13`, and card-init command responses (`CMD0`,
//! `CMD8`, `CMD55`, `ACMD41`, `CMD2`, `CMD3`, `CMD7`, `CMD9`, `CMD16`).

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub const REG_SDMA_ADDR: u32 = 0x00;
pub const REG_BLK_SIZE_CNT: u32 = 0x04;
pub const REG_ARGUMENT: u32 = 0x08;
pub const REG_XFER_CMD: u32 = 0x0C;
pub const REG_RESP0: u32 = 0x10;
pub const REG_RESP1: u32 = 0x14;
pub const REG_RESP2: u32 = 0x18;
pub const REG_RESP3: u32 = 0x1C;
pub const REG_PRESENT_STATE: u32 = 0x24;
pub const REG_HOST_CTRL: u32 = 0x28;
pub const REG_CLK_RST_CTRL: u32 = 0x2C;
pub const REG_INT_STATUS: u32 = 0x30;
pub const REG_INT_STATUS_EN: u32 = 0x34;
pub const REG_INT_SIG_EN: u32 = 0x38;

/// `+0x2C` bit flags.
pub const CLK_INTERNAL_EN: u32 = 1 << 0;
pub const CLK_INTERNAL_STABLE: u32 = 1 << 1;
pub const CLK_SD_EN: u32 = 1 << 2;
pub const SW_RST_ALL: u32 = 1 << 24;
pub const SW_RST_CMD: u32 = 1 << 25;
pub const SW_RST_DAT: u32 = 1 << 26;
pub const SW_RST_MASK: u32 = SW_RST_ALL | SW_RST_CMD | SW_RST_DAT;

/// `+0x30` interrupt status bits.
pub const INT_CMD_COMPLETE: u32 = 1 << 0;
pub const INT_XFER_COMPLETE: u32 = 1 << 1;
pub const INT_ERR: u32 = 1 << 15;
pub const INT_CMD_TIMEOUT: u32 = 1 << 16;

/// R1 status response indicating `READY_FOR_DATA` in transfer/standby state.
pub const R1_READY_FOR_DATA: u32 = 0x0000_0900;

/// Maximum single SDMA transfer length (16 MiB cap prevents guest-driven OOM).
pub const MAX_SDMA_LEN: usize = 16 * 1024 * 1024;

/// DMA side-effect requested by a command write to `REG_XFER_CMD`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SdioAction {
    None,
    Read {
        sdma_addr: u32,
        byte_offset: u64,
        len: usize,
    },
    Write {
        sdma_addr: u32,
        byte_offset: u64,
        len: usize,
    },
    /// Write a zero-filled `SWITCH_FUNC` (CMD6) status buffer to `sdma_addr`.
    SwitchStatus {
        sdma_addr: u32,
        len: usize,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Sdio {
    regs: HashMap<u32, u32>,
    /// Optional raw FAT32 SD card image loaded via `--sd <path>`.
    pub image: Option<Vec<u8>>,
    /// Optional backing file path for persisting `CMD24`/`CMD25` sector writes to disk.
    pub backing_path: Option<PathBuf>,
    /// Block-addressed SDHC mode (default `true` for `fpdoom`).
    pub sdhc: bool,
    /// Log newly seen SDIO commands / unhandled register offsets to stderr.
    pub log_unhandled: bool,
    app_cmd: bool,
    seen_cmds: HashSet<u8>,
    seen_offsets: HashSet<(u32, bool)>,
}

impl Sdio {
    pub fn new() -> Self {
        Self {
            regs: HashMap::new(),
            image: None,
            backing_path: None,
            sdhc: true,
            log_unhandled: false,
            app_cmd: false,
            seen_cmds: HashSet::new(),
            seen_offsets: HashSet::new(),
        }
    }

    /// Load an in-memory SD card image (does not write back to disk).
    pub fn load_image(&mut self, data: Vec<u8>) {
        self.image = Some(data);
        self.backing_path = None;
    }

    /// Load a raw SD card image from disk and persist future `CMD24`/`CMD25` writes back to it.
    pub fn load_image_file(&mut self, path: impl Into<PathBuf>) -> io::Result<()> {
        let path = path.into();
        let data = fs::read(&path)?;
        self.image = Some(data);
        self.backing_path = Some(path);
        Ok(())
    }

    /// Write sector bytes into the in-memory image and persist them to `backing_path` if set.
    /// Returns an I/O error if persisting to disk fails so the bus can surface `INT_ERR`.
    pub fn write_sectors(&mut self, byte_offset: u64, data: &[u8]) -> io::Result<()> {
        let Some(img) = &mut self.image else {
            return Ok(());
        };
        let start = byte_offset as usize;
        if start >= img.len() {
            return Ok(());
        }
        let copy_len = (img.len() - start).min(data.len());
        let slice = &data[..copy_len];
        img[start..start + copy_len].copy_from_slice(slice);

        if let Some(path) = &self.backing_path {
            let res = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .and_then(|mut f| {
                    f.seek(SeekFrom::Start(byte_offset))?;
                    f.write_all(slice)?;
                    f.flush()
                });
            if let Err(e) = res {
                eprintln!(
                    "[SDIO0 WRITE ERR] failed to persist {} bytes at 0x{byte_offset:X} to {}: {e}",
                    copy_len,
                    path.display()
                );
                return Err(e);
            }
        }
        Ok(())
    }

    /// Latch `INT_ERR` in `REG_INT_STATUS` (e.g. after a backing-file write failure).
    pub fn set_error_status(&mut self) {
        let cur = *self.regs.get(&REG_INT_STATUS).unwrap_or(&0);
        self.regs.insert(REG_INT_STATUS, cur | INT_ERR);
    }

    pub fn has_card(&self) -> bool {
        self.image.is_some()
    }

    pub fn read32(&mut self, offset: u32) -> u32 {
        match offset {
            REG_SDMA_ADDR
            | REG_BLK_SIZE_CNT
            | REG_ARGUMENT
            | REG_XFER_CMD
            | REG_RESP0
            | REG_RESP1
            | REG_RESP2
            | REG_RESP3
            | REG_HOST_CTRL
            | REG_CLK_RST_CTRL
            | REG_INT_STATUS
            | REG_INT_STATUS_EN
            | REG_INT_SIG_EN => *self.regs.get(&offset).unwrap_or(&0),
            REG_PRESENT_STATE => {
                // Bit 16: card inserted, bit 18: card detect pin level.
                let mut val = *self.regs.get(&offset).unwrap_or(&0);
                if self.has_card() {
                    val |= (1 << 16) | (1 << 18);
                } else {
                    val &= !(1 << 16);
                }
                val
            }
            _ => {
                self.note_unhandled(offset, false, 0);
                *self.regs.get(&offset).unwrap_or(&0)
            }
        }
    }

    pub fn write32(&mut self, offset: u32, val: u32) -> SdioAction {
        match offset {
            REG_CLK_RST_CTRL => {
                // Auto-clear software reset bits (24..=26).
                let mut next = val & !SW_RST_MASK;
                // Reflect clock-stable immediately when internal or SD clock is enabled.
                if (next & (CLK_INTERNAL_EN | CLK_SD_EN)) != 0 {
                    next |= CLK_INTERNAL_STABLE;
                } else {
                    next &= !CLK_INTERNAL_STABLE;
                }
                self.regs.insert(offset, next);
                SdioAction::None
            }
            REG_INT_STATUS => {
                // Write-1-to-clear.
                let cur = *self.regs.get(&offset).unwrap_or(&0);
                self.regs.insert(offset, cur & !val);
                SdioAction::None
            }
            REG_XFER_CMD => self.exec_cmd(val),
            REG_SDMA_ADDR
            | REG_BLK_SIZE_CNT
            | REG_ARGUMENT
            | REG_RESP0
            | REG_RESP1
            | REG_RESP2
            | REG_RESP3
            | REG_PRESENT_STATE
            | REG_HOST_CTRL
            | REG_INT_STATUS_EN
            | REG_INT_SIG_EN => {
                self.regs.insert(offset, val);
                SdioAction::None
            }
            _ => {
                self.note_unhandled(offset, true, val);
                self.regs.insert(offset, val);
                SdioAction::None
            }
        }
    }

    fn exec_cmd(&mut self, val: u32) -> SdioAction {
        self.regs.insert(REG_XFER_CMD, val);
        let cmd_idx = ((val >> 24) & 0x3F) as u8;
        let arg = *self.regs.get(&REG_ARGUMENT).unwrap_or(&0);

        if self.log_unhandled && self.seen_cmds.insert(cmd_idx) {
            eprintln!(
                "[SDIO0 CMD] cmd=CMD{cmd_idx} raw=0x{val:08X} arg=0x{arg:08X} card={}",
                self.has_card()
            );
        }

        let cur_sts = *self.regs.get(&REG_INT_STATUS).unwrap_or(&0);

        // No card image attached: keep clean CMD timeout behavior.
        if !self.has_card() {
            self.regs
                .insert(REG_INT_STATUS, cur_sts | INT_ERR | INT_CMD_TIMEOUT);
            return SdioAction::None;
        }

        let blk_reg = *self.regs.get(&REG_BLK_SIZE_CNT).unwrap_or(&0);
        let raw_size = (blk_reg & 0x0FFF) as usize;
        let blk_size = if raw_size == 0 { 512 } else { raw_size };
        let raw_count = ((blk_reg >> 16) & 0xFFFF) as usize;
        let blk_count = if raw_count == 0 { 1 } else { raw_count };
        let sdma_addr = *self.regs.get(&REG_SDMA_ADDR).unwrap_or(&0);
        // In SDHC mode, command argument is always a 512-byte sector address
        // regardless of the programmed block size.
        let byte_offset = if self.sdhc {
            (arg as u64).saturating_mul(512)
        } else {
            arg as u64
        };
        let xfer_len = blk_count.saturating_mul(blk_size);

        if self.app_cmd && cmd_idx == 41 {
            self.app_cmd = false;
            // OCR: card ready (bit 31), SDHC CCS (bit 30), 3.2-3.4V window.
            self.regs.insert(REG_RESP0, 0xC0FF_8000);
            self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
            return SdioAction::None;
        }
        self.app_cmd = false;

        match cmd_idx {
            // Read Single / Multiple Block
            17 | 18 => {
                if xfer_len > MAX_SDMA_LEN {
                    self.regs.insert(REG_INT_STATUS, cur_sts | INT_ERR);
                    return SdioAction::None;
                }
                self.regs.insert(REG_RESP0, R1_READY_FOR_DATA);
                self.regs.insert(
                    REG_INT_STATUS,
                    cur_sts | INT_CMD_COMPLETE | INT_XFER_COMPLETE,
                );
                SdioAction::Read {
                    sdma_addr,
                    byte_offset,
                    len: xfer_len,
                }
            }
            // Write Single / Multiple Block
            24 | 25 => {
                if xfer_len > MAX_SDMA_LEN {
                    self.regs.insert(REG_INT_STATUS, cur_sts | INT_ERR);
                    return SdioAction::None;
                }
                self.regs.insert(REG_RESP0, R1_READY_FOR_DATA);
                self.regs.insert(
                    REG_INT_STATUS,
                    cur_sts | INT_CMD_COMPLETE | INT_XFER_COMPLETE,
                );
                SdioAction::Write {
                    sdma_addr,
                    byte_offset,
                    len: xfer_len,
                }
            }
            // Stop Transmission / Send Status / Set Blocklen / Switch Function (CMD6 / ACMD6)
            6 | 12 | 13 | 16 => {
                self.regs.insert(REG_RESP0, R1_READY_FOR_DATA);
                let mut flags = INT_CMD_COMPLETE;
                // CMD6 (SWITCH_FUNC) passes a 64-byte status buffer (DATA_PRESENT bit 21).
                let action = if (val & (1 << 21)) != 0 {
                    flags |= INT_XFER_COMPLETE;
                    SdioAction::SwitchStatus {
                        sdma_addr,
                        len: 64,
                    }
                } else {
                    SdioAction::None
                };
                self.regs.insert(REG_INT_STATUS, cur_sts | flags);
                action
            }
            // Go Idle State
            0 => {
                self.regs.insert(REG_RESP0, 0);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            // Send Interface Condition (echo voltage/check pattern)
            8 => {
                self.regs.insert(REG_RESP0, arg);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            // App Command prefix
            55 => {
                self.app_cmd = true;
                self.regs.insert(REG_RESP0, 0x0000_0120);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            // All Send CID
            2 => {
                self.regs.insert(REG_RESP0, 0x0000_0001);
                self.regs.insert(REG_RESP1, 0x454D_5530);
                self.regs.insert(REG_RESP2, 0x5343_3635);
                self.regs.insert(REG_RESP3, 0x0001_0000);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            // Send Relative Address (RCA = 0x0001)
            3 => {
                self.regs.insert(REG_RESP0, 0x0001_0000);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            // Select/Deselect Card
            7 => {
                self.regs.insert(REG_RESP0, 0x0000_0700);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            // Send CSD (SDHC v2 dummy)
            9 => {
                let c_size = self
                    .image
                    .as_ref()
                    .map(|img| ((img.len() as u64) / (512 * 1024)).saturating_sub(1) as u32)
                    .unwrap_or(0);
                self.regs.insert(REG_RESP0, 0x0A40_4000);
                self.regs.insert(REG_RESP1, (c_size << 8) & 0xFFFF_FF00);
                self.regs.insert(REG_RESP2, 0x5B59_0000);
                self.regs.insert(REG_RESP3, 0x0040_0E00);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
            _ => {
                self.regs.insert(REG_RESP0, R1_READY_FOR_DATA);
                self.regs.insert(REG_INT_STATUS, cur_sts | INT_CMD_COMPLETE);
                SdioAction::None
            }
        }
    }

    fn note_unhandled(&mut self, offset: u32, is_write: bool, val: u32) {
        if self.log_unhandled && self.seen_offsets.insert((offset, is_write)) {
            let dir = if is_write { "W" } else { "R" };
            eprintln!("[SDIO0 UNHANDLED {dir}32] off=0x{offset:03X} val=0x{val:08X}");
        }
    }
}
