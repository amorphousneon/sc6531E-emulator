//! Stage-1 SC6531E / itel i2163 peripheral models.

pub mod adi;
pub mod aon_apb;
pub mod clocks;
pub mod display;
pub mod dsp;
pub mod eic;
pub mod gpio;
pub mod intc;
pub mod keypad;
pub mod picture;
pub mod pinmux;
pub mod sdio;
pub mod sfc;
pub mod smc;
pub mod timer;
pub mod usb;
pub mod zip;

pub use adi::Adi;
pub use aon_apb::AonApb;
pub use clocks::{AhbClks, CgaClks};
pub use display::{Display, FB_HEIGHT, FB_WIDTH, Gc9106, Lcdc, Lcm, PanelLayout};
pub use dsp::Dsp;
pub use eic::DigitalEic;
pub use gpio::Gpio;
pub use intc::Intc;
pub use keypad::{Keypad, key_code};
pub use picture::Picture;
pub use pinmux::Pinmux;
pub use sdio::Sdio;
pub use sfc::Sfc;
pub use smc::Smc;
pub use timer::AonTimer;
pub use usb::UsbUdc;
pub use zip::{ZipAction, ZipDec, sprd_lzma_decompress, sprd_lzma_decompress_checked, sprd_lzma_header_size};
