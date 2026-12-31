//! Unit tests for the SC6531E Stage-1 bus and peripherals.

use sc6531e_emu::bus::{Bus, Sc6531eBus, mem_map};
use sc6531e_emu::config::ChipVariant;
use sc6531e_emu::periph::dsp::{ACK_ALL, CMD_START};
use sc6531e_emu::periph::{FB_WIDTH, key_code};

#[test]
fn psram_alias_and_nor_readonly() {
    let mut bus = Sc6531eBus::new();
    bus.load_flash(&[0x12, 0x34, 0x56, 0x78]);
    assert_eq!(bus.read32(mem_map::NOR_BASE), 0x7856_3412);
    assert_eq!(bus.read32(mem_map::NOR_ALIAS_BASE), 0x7856_3412);
    bus.write32(mem_map::NOR_BASE, 0xDEAD_BEEF);
    bus.write32(mem_map::NOR_ALIAS_BASE, 0xDEAD_BEEF);
    assert_eq!(bus.read32(mem_map::NOR_BASE), 0x7856_3412, "NOR must be read-only");
    assert_eq!(bus.read32(mem_map::NOR_ALIAS_BASE), 0x7856_3412);

    // Write via 0x1400_0000 alias, read via 0x0400_0000 base and vice versa.
    bus.write32(mem_map::PSRAM_ALIAS_BASE + 0x100, 0xCAFE_BABE);
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x100), 0xCAFE_BABE);
    bus.write32(mem_map::PSRAM_BASE + 0x104, 0x1122_3344);
    assert_eq!(bus.read32(mem_map::PSRAM_ALIAS_BASE + 0x104), 0x1122_3344);

    // SRAM scratch area around reset stack.
    bus.write32(mem_map::SRAM_RESET_SP - 4, 0x55AA_1234);
    assert_eq!(bus.read32(mem_map::SRAM_RESET_SP - 4), 0x55AA_1234);
}

#[test]
fn chip_id_and_aon_apb_set_clr() {
    let mut bus = Sc6531eBus::new();
    assert_eq!(bus.read32(0x8B00_035C), 0x3632_0000);
    assert_eq!(bus.read32(0x8B00_0360), 0x5343_3635);
    assert_eq!(bus.read32(0x8B00_0364), 0x0000_0001);

    // Backing R/W storage for CPU freq & LCM reset.
    bus.write32(0x8B00_004C, 0x0000_00A5);
    assert_eq!(bus.read32(0x8B00_004C), 0x0000_00A5);
    bus.write32(0x8B00_0224, 0x1);
    assert_eq!(bus.read32(0x8B00_0224), 0x1);

    // SET (+0x1068) / CLR (+0x2068) alias pairs.
    bus.write32(0x8B00_1068, 0b1010);
    assert_eq!(bus.read32(0x8B00_0068), 0b1010);
    bus.write32(0x8B00_1068, 0b0101);
    assert_eq!(bus.read32(0x8B00_0068), 0b1111);
    bus.write32(0x8B00_2068, 0b0110);
    assert_eq!(bus.read32(0x8B00_0068), 0b1001);
}

#[test]
fn aon_timer_advancement_and_countdown() {
    let mut bus = Sc6531eBus::new();
    let t0 = bus.read32(0x8100_0024);
    bus.tick(208 * 10);
    let t1 = bus.read32(0x8100_0024);
    assert_eq!(t1, t0 + 10);

    // Wraps at 23 bits (0x7F_FFFF).
    bus.write32(0x8100_0024, 0x007F_FFFE);
    bus.tick(208 * 4);
    assert_eq!(bus.read32(0x8100_0024), 2);

    // Real SC6531E TIM2 layout: +0x40 LOAD, +0x44 VALUE, +0x48 CTRL (bit 7 = enable), +0x4C INT.
    bus.write32(0x8100_0040, 100);
    bus.write32(0x8100_0048, 0x80); // enable (one-shot)
    assert_eq!(bus.read32(0x8100_0044), 100);
    bus.tick(8 * 10); // TIM2 runs at 26 MHz (8 CPU cycles/tick)
    assert_eq!(bus.read32(0x8100_0044), 90);
}

#[test]
fn adi_sc1161_fifo_and_indirect_read() {
    let mut bus = Sc6531eBus::new();
    let sts = bus.read32(0x8200_0004);
    assert_ne!(sts & (1 << 21), 0, "FIFO empty bit 21 must be 1");
    assert_eq!(sts & (1 << 22), 0, "FIFO full bit 22 must be 0");

    // Direct 32-bit read of SC1161 analog window at +0x1400.
    assert_eq!(bus.read32(0x8200_1400), 0x1161_A000);

    // Indirect read via +0x08 cmd / +0x0C data.
    bus.write32(0x8200_0008, 0x0000);
    let rd_lo = bus.read32(0x8200_000C);
    assert_eq!(rd_lo & (1 << 31), 0, "not-busy bit 31 must be 0");
    assert_eq!(rd_lo & 0xFFFF, 0xA000);

    bus.write32(0x8200_0008, 0x0004);
    let rd_hi = bus.read32(0x8200_000C);
    assert_eq!(rd_hi & (1 << 31), 0, "not-busy bit 31 must be 0");
    assert_eq!((rd_hi >> 16) & 0x0FFF, 0x0004, "ADI_RD_DATA must echo offset in bits 27..16");
    assert_eq!(rd_hi & 0xFFFF, 0x1161);
}

#[test]
fn gc9106_caset_raset_ramwr_and_lcdc() {
    let mut bus = Sc6531eBus::new();
    // LCM status bit 1 = 0 (not busy).
    assert_eq!(bus.read32(0x2080_0000) & (1 << 1), 0);
    // LCDC IRQ raw bit 0 = 1 (frame-end ready).
    assert_ne!(bus.read32(0x20D0_011C) & 1, 0);

    let cmd = 0x6000_0000u32;
    let dat = 0x6002_0000u32; // bit 17 = 1

    // CASET: col 10..=11
    bus.write16(cmd, 0x2A);
    bus.write16(dat, 0);
    bus.write16(dat, 10);
    bus.write16(dat, 0);
    bus.write16(dat, 11);

    // RASET: row 20..=21
    bus.write16(cmd, 0x2B);
    bus.write16(dat, 0);
    bus.write16(dat, 20);
    bus.write16(dat, 0);
    bus.write16(dat, 21);

    // RAMWR: write 4 RGB565 pixels (fills 2x2 rect)
    bus.write16(cmd, 0x2C);
    bus.write16(dat, 0xF800); // (10, 20) red
    bus.write16(dat, 0x07E0); // (11, 20) green
    bus.write16(dat, 0x001F); // (10, 21) blue
    bus.write16(dat, 0xFFFF); // (11, 21) white

    let fb = &bus.display.gc9106.framebuffer;
    assert_eq!(fb[20 * FB_WIDTH + 10], 0xF800);
    assert_eq!(fb[20 * FB_WIDTH + 11], 0x07E0);
    assert_eq!(fb[21 * FB_WIDTH + 10], 0x001F);
    assert_eq!(fb[21 * FB_WIDTH + 11], 0xFFFF);

    // Keypad idle state: INT_RAW = 0, KEY_STATUS = 0x08 (bit 3 invalid/empty).
    assert_eq!(bus.read32(0x8700_0008), 0);
    assert_eq!(bus.read32(0x8700_002C), 0x08);
}

#[test]
fn keypad_matrix_press_release_queue_and_clear() {
    let mut bus = Sc6531eBus::new();

    // Press CENTER (row 1, col 1 -> 0x11) and verify press edge event.
    bus.keypad.set_key(key_code::CENTER, true);
    // Repeated key_down while held must NOT enqueue duplicate press events.
    bus.keypad.set_key(key_code::CENTER, true);
    assert_eq!(bus.read32(0x8700_0008), 1 << 0, "slot 0 PRESS bit must be set");
    assert_eq!(bus.read32(0x8700_002C), 0x11, "CENTER is (row=1, col=1)");
    assert_eq!(bus.read32(0x8700_002C) & 0x08, 0, "bit 3 must be 0 for valid key");

    // Release CENTER while press is still latched -> both raw bits are held.
    bus.keypad.set_key(key_code::CENTER, false);
    assert_eq!(
        bus.read32(0x8700_0008),
        (1 << 0) | (1 << 4),
        "press + release raw bits are latched independently"
    );
    // MOCOR ISR clears raw bits before checking KEY_STATUS bit 3 and before its
    // deferred handler decodes the key code, so KEY_STATUS must survive INT_CLR.
    assert_eq!(bus.read32(0x8700_002C), 0x11);

    bus.write32(0x8700_0010, 0x0FFF);
    assert_eq!(bus.read32(0x8700_0008), 0);
    assert_eq!(
        bus.read32(0x8700_002C),
        0x11,
        "KPD_KEY_STATUS latches last slot code across release and INT_CLR"
    );
    // Clearing KPD_INT_CLR must not disturb the latched key status.
    assert_eq!(bus.read32(0x8700_002C) & 0x08, 0);

    // Verify (col << 4) | row encoding matches live SC6531E hardware behavior.
    assert_eq!(key_code::UP, 0x10); // row 0, col 1
    assert_eq!(key_code::LEFT, 0x01); // row 1, col 0
    assert_eq!(key_code::RIGHT, 0x21); // row 1, col 2
    assert_eq!(key_code::DOWN, 0x12); // row 2, col 1
}

#[test]
fn smc_psram_id_probe_mode() {
    let mut bus = Sc6531eBus::new();
    bus.print_unhandled = false;

    // Seed normal PSRAM bytes first.
    bus.write8(mem_map::PSRAM_BASE, 0xAA);
    bus.write8(mem_map::PSRAM_BASE + 1, 0xBB);
    bus.write8(mem_map::PSRAM_BASE + 2, 0xCC);

    // Enter ID-probe mode (SMC +0x84 bit 0 = 0).
    bus.write32(0x2000_0084, 0);
    assert_eq!(bus.read8(mem_map::PSRAM_BASE + 1) & 0x1F, 0x0D);
    assert_eq!(bus.read8(mem_map::PSRAM_BASE + 2), 0x00);
    // Writes during ID mode must not corrupt PSRAM.
    bus.write8(mem_map::PSRAM_BASE, 0x12);

    // Exit ID-probe mode (SMC +0x84 bit 0 = 1) -> normal PSRAM intact.
    bus.write32(0x2000_0084, 1);
    assert_eq!(bus.read8(mem_map::PSRAM_BASE), 0xAA);
    assert_eq!(bus.read8(mem_map::PSRAM_BASE + 1), 0xBB);
    assert_eq!(bus.read8(mem_map::PSRAM_BASE + 2), 0xCC);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn sdio0_cmd6_data_present_sets_xfer_complete() {
    let mut bus = Sc6531eBus::new();
    bus.sdio.log_unhandled = false;
    bus.sdio.load_image(vec![0u8; 4096]);

    // ACMD6 (no DATA_PRESENT bit 21) -> CMD_COMPLETE only (0x01).
    bus.write32(0x2070_0030, 0xFFFF_FFFF);
    bus.write32(0x2070_000C, 0x061A_0000);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x1);

    // CMD6 SWITCH_FUNC (DATA_PRESENT bit 21 set) -> CMD_COMPLETE | XFER_COMPLETE (0x03).
    bus.write32(0x2070_0030, 0xFFFF_FFFF);
    bus.write32(0x2070_000C, 0x063A_0010);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x3);
}

#[test]
fn orientation_dpad_remap_and_rgba_rotation() {
    use sc6531e_emu::periph::FB_HEIGHT;
    use sc6531e_emu::ui::{DpadDir, Orientation, rotate_rgba};

    // Exact D-pad remapping per spec.
    assert_eq!(Orientation::Deg0.remap_dpad(DpadDir::Up), key_code::UP);
    assert_eq!(Orientation::Deg0.remap_dpad(DpadDir::Down), key_code::DOWN);
    assert_eq!(Orientation::Deg0.remap_dpad(DpadDir::Left), key_code::LEFT);
    assert_eq!(Orientation::Deg0.remap_dpad(DpadDir::Right), key_code::RIGHT);

    assert_eq!(Orientation::Deg90Cw.remap_dpad(DpadDir::Up), key_code::LEFT);
    assert_eq!(Orientation::Deg90Cw.remap_dpad(DpadDir::Right), key_code::UP);
    assert_eq!(Orientation::Deg90Cw.remap_dpad(DpadDir::Down), key_code::RIGHT);
    assert_eq!(Orientation::Deg90Cw.remap_dpad(DpadDir::Left), key_code::DOWN);

    assert_eq!(Orientation::Deg180.remap_dpad(DpadDir::Up), key_code::DOWN);
    assert_eq!(Orientation::Deg180.remap_dpad(DpadDir::Down), key_code::UP);
    assert_eq!(Orientation::Deg180.remap_dpad(DpadDir::Left), key_code::RIGHT);
    assert_eq!(Orientation::Deg180.remap_dpad(DpadDir::Right), key_code::LEFT);

    assert_eq!(Orientation::Deg270Cw.remap_dpad(DpadDir::Up), key_code::RIGHT);
    assert_eq!(Orientation::Deg270Cw.remap_dpad(DpadDir::Right), key_code::DOWN);
    assert_eq!(Orientation::Deg270Cw.remap_dpad(DpadDir::Down), key_code::LEFT);
    assert_eq!(Orientation::Deg270Cw.remap_dpad(DpadDir::Left), key_code::UP);

    // Corner pixel rotation sanity check: mark top-left (0, 0) red.
    let mut src = vec![0u8; FB_WIDTH * FB_HEIGHT * 4];
    src[0..4].copy_from_slice(&[255, 0, 0, 255]);
    let mut dst = Vec::new();

    let (w90, h90) = rotate_rgba(&src, &mut dst, Orientation::Deg90Cw);
    assert_eq!((w90, h90), (160, 128));
    // (0, 0) -> (159, 0)
    assert_eq!(&dst[159 * 4..159 * 4 + 4], &[255, 0, 0, 255]);

    let (w180, h180) = rotate_rgba(&src, &mut dst, Orientation::Deg180);
    assert_eq!((w180, h180), (128, 160));
    let last = ((FB_HEIGHT - 1) * FB_WIDTH + (FB_WIDTH - 1)) * 4;
    assert_eq!(&dst[last..last + 4], &[255, 0, 0, 255]);

    let (w270, h270) = rotate_rgba(&src, &mut dst, Orientation::Deg270Cw);
    assert_eq!((w270, h270), (160, 128));
    // (0, 0) -> (0, 127)
    let bl = (127 * 160) * 4;
    assert_eq!(&dst[bl..bl + 4], &[255, 0, 0, 255]);
}

#[test]
fn key_sensitivity_and_realtime_syst_value() {
    use sc6531e_emu::periph::Keypad;
    use sc6531e_emu::ui::{KeyFilter, KeySensitivity};
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let mut kpd = Keypad::new();
    let mut flt = KeyFilter::new();

    // SlowMenu: first press goes through, rapid re-press within 180ms is suppressed.
    flt.update(&mut kpd, key_code::DOWN, true, KeySensitivity::SlowMenu, t0);
    assert_eq!(kpd.read32(0x08), 1 << 0);
    kpd.write32(0x10, 0x0FFF);
    flt.update(&mut kpd, key_code::DOWN, false, KeySensitivity::SlowMenu, t0 + Duration::from_millis(20));
    assert_eq!(kpd.read32(0x08), 1 << 4);
    kpd.write32(0x10, 0x0FFF);
    flt.update(&mut kpd, key_code::DOWN, true, KeySensitivity::SlowMenu, t0 + Duration::from_millis(50));
    assert_eq!(kpd.read32(0x08), 0, "rapid press within 180ms must be throttled");
    flt.update(&mut kpd, key_code::DOWN, false, KeySensitivity::SlowMenu, t0 + Duration::from_millis(60));
    flt.update(&mut kpd, key_code::DOWN, true, KeySensitivity::SlowMenu, t0 + Duration::from_millis(200));
    assert_eq!(kpd.read32(0x08), 1 << 0, "press after 180ms cooldown must fire");

    // TapOnly: single key-down latches press + release raw bits together (0x11).
    flt.reset(&mut kpd);
    flt.update(&mut kpd, key_code::CENTER, true, KeySensitivity::TapOnly, t0);
    assert_eq!(kpd.read32(0x08), (1 << 0) | (1 << 4));
    kpd.write32(0x10, 0x0FFF);
    assert_eq!(kpd.read32(0x08), 0);

    // Realtime SYST_VALUE ignores CPU cycle ticks and stays stable across double reads.
    let mut bus = Sc6531eBus::new();
    bus.timer.set_realtime_syst(true);
    let r0 = bus.read32(0x8100_300C);
    bus.tick(2_080 * 500);
    assert_eq!(bus.read32(0x8100_300C), r0, "cycles must not accelerate realtime SYST_VALUE");
    assert_eq!(bus.read32(0x8100_300C), r0, "double-read debounce must remain equal");
}

#[test]
fn lcdc_clears_out_of_rect_rows_to_bg_color() {
    let mut bus = Sc6531eBus::new();
    // Seed stale pixels in bottom rows (simulating leftover garbage strip).
    bus.display.gc9106.framebuffer.fill(0xF800);

    // Configure 128x100 RGB565 layer at (0, 0) in PSRAM with black bg_color.
    let fb_addr = mem_map::PSRAM_BASE + 0x1000;
    bus.write16(fb_addr, 0x07E0); // (0, 0) green
    bus.write32(0x20D0_0010, 0x0000_0000); // bg_color = black
    bus.write32(0x20D0_0020, 0x0000_0251); // img_ctrl bit 0 = enabled
    bus.write32(0x20D0_0024, fb_addr >> 2); // word-shifted base
    bus.write32(0x20D0_002C, (100 << 16) | 128);
    bus.write32(0x20D0_0030, 128);
    bus.write32(0x20D0_0034, 0);
    // CAP block → stream the composed picture to the panel (fpdoom `lcdc_init`).
    bus.write32(0x20D0_00E0, 0x0000_0020);
    bus.write32(0x20D0_00E4, mem_map::SPI1_BASE >> 2);
    bus.write32(0x20D0_0000, 0x0B); // refresh!

    assert_eq!(bus.display.gc9106.framebuffer[0], 0x07E0);
    assert_eq!(
        bus.display.gc9106.framebuffer[130 * FB_WIDTH],
        0x0000,
        "rows below active LCDC rect must be cleared to bg_color"
    );
}

#[test]
fn dynamic_panel_geometry_160x128_unclipped_and_manual_override() {
    use sc6531e_emu::periph::PanelLayout;

    let mut bus = Sc6531eBus::new();
    let fb_addr = mem_map::PSRAM_BASE + 0x2000;

    // Seed a 160x128 RGB565 frame with distinct pixels at (0, 0) and (159, 0) and (159, 127).
    bus.write16(fb_addr, 0xF800); // (0, 0) red
    bus.write16(fb_addr + 159 * 2, 0x07E0); // (159, 0) green
    bus.write16(fb_addr + (127 * 160 + 159) * 2, 0x001F); // (159, 127) blue

    // LCDC configured for 160x128 landscape (Auto mode must switch dynamically).
    bus.write32(0x20D0_0004, (128 << 16) | 160); // disp_size
    bus.write32(0x20D0_0010, 0x0000_0000); // bg_color
    bus.write32(0x20D0_0020, 0x0000_0251); // img_ctrl enabled
    bus.write32(0x20D0_0024, fb_addr >> 2);
    bus.write32(0x20D0_002C, (128 << 16) | 160);
    bus.write32(0x20D0_0030, 160);
    bus.write32(0x20D0_0034, 0);
    // CAP block → stream the composed picture to the panel (fpdoom `lcdc_init`).
    bus.write32(0x20D0_00E0, 0x0000_0020);
    bus.write32(0x20D0_00E4, mem_map::SPI1_BASE >> 2);
    bus.write32(0x20D0_0000, 0x0B); // refresh!

    let mut rgba = Vec::new();
    let (w, h) = bus.display.gc9106.to_rgba8(&mut rgba);
    assert_eq!((w, h), (160, 128));
    assert_eq!(rgba.len(), 160 * 128 * 4);
    assert_eq!(bus.display.gc9106.framebuffer[0], 0xF800);
    assert_eq!(bus.display.gc9106.framebuffer[159], 0x07E0, "x=159 must not be clipped");
    assert_eq!(bus.display.gc9106.framebuffer[127 * 160 + 159], 0x001F);
    // Verify RGBA byte at (159, 0) is pure green.
    assert_eq!(&rgba[159 * 4..159 * 4 + 4], &[0, 255, 0, 255]);

    // Manual override to Portrait 128x160 re-blits immediately.
    bus.set_panel_layout(PanelLayout::Portrait128x160);
    let (pw, ph) = bus.display.gc9106.to_rgba8(&mut rgba);
    assert_eq!((pw, ph), (128, 160));
    assert_eq!(rgba.len(), 128 * 160 * 4);

    // Manual override back to Landscape 160x128 restores x=159.
    bus.set_panel_layout(PanelLayout::Landscape160x128);
    assert_eq!(bus.display.gc9106.framebuffer[159], 0x07E0);

    // MADCTL MV bit (0x20) triggers 160x128 in Auto mode even without LCDC.
    bus.display.gc9106.layout_mode = PanelLayout::Auto;
    bus.write16(0x6000_0000, 0x36);
    bus.write16(0x6002_0000, 0x60); // MV | MX
    assert_eq!((bus.display.gc9106.fb_width, bus.display.gc9106.fb_height), (160, 128));
}

#[test]
fn auto_dpad_rotation_for_landscape_madctl_and_override() {
    use sc6531e_emu::ui::{DpadDir, KeyRotation, Orientation, effective_dpad_orientation};

    // Portrait 128x160 -> 0° identity.
    let p = effective_dpad_orientation(Orientation::Deg0, KeyRotation::Auto, 128, 160, 0x00);
    assert_eq!(p, Orientation::Deg0);

    // Landscape 160x128 with MADCTL 0x60 (MV|MX, fpdoom --rotate 3) + Rotate 0° -> 90° CCW.
    let d3 = effective_dpad_orientation(Orientation::Deg0, KeyRotation::Auto, 160, 128, 0x60);
    assert_eq!(d3, Orientation::Deg270Cw);
    assert_eq!(d3.remap_dpad(DpadDir::Up), key_code::RIGHT);
    assert_eq!(d3.remap_dpad(DpadDir::Down), key_code::LEFT);
    assert_eq!(d3.remap_dpad(DpadDir::Left), key_code::UP);
    assert_eq!(d3.remap_dpad(DpadDir::Right), key_code::DOWN);

    // Landscape 160x128 with MADCTL 0xA0 (MV|MY, fpdoom --rotate 1) -> 90° CW.
    let d1 = effective_dpad_orientation(Orientation::Deg0, KeyRotation::Auto, 160, 128, 0xA0);
    assert_eq!(d1, Orientation::Deg90Cw);
    assert_eq!(d1.remap_dpad(DpadDir::Up), key_code::LEFT);
    assert_eq!(d1.remap_dpad(DpadDir::Right), key_code::UP);

    // Composition with manual Rotate: F2 adds quarter-turns mod 4 (90° CW + 90° CCW = 0°).
    let composed =
        effective_dpad_orientation(Orientation::Deg90Cw, KeyRotation::Auto, 160, 128, 0x60);
    assert_eq!(composed, Orientation::Deg0);

    // Manual KeyRot override ignores screen rotation & MADCTL.
    let ov = effective_dpad_orientation(
        Orientation::Deg90Cw,
        KeyRotation::Fixed(Orientation::Deg180),
        160,
        128,
        0x60,
    );
    assert_eq!(ov, Orientation::Deg180);
}

#[test]
fn unhandled_mmio_is_deduplicated() {
    let mut bus = Sc6531eBus::new();
    bus.print_unhandled = false;
    bus.current_pc = 0x1400_0040;
    assert_eq!(bus.read32(0x8E00_0010), 0);
    assert_eq!(bus.read32(0x8E00_0010), 0); // duplicate (pc, addr, R)
    bus.write32(0x8E00_0010, 1); // distinct (is_write = true)
    assert_eq!(bus.unhandled_count(), 2);
}

#[test]
fn sdio0_clock_stable_reset_and_no_card_timeout() {
    let mut bus = Sc6531eBus::new();
    bus.sdio.log_unhandled = false;

    // Writing SD_CLK_EN (bit 2) sets INTERNAL_CLK_STABLE (bit 1) immediately.
    bus.write32(0x2070_002C, 0x04);
    let clk = bus.read32(0x2070_002C);
    assert_ne!(clk & 0x02, 0, "INTERNAL_CLK_STABLE must be set when clock enabled");
    assert_ne!(clk & 0x04, 0);

    // Writing SW reset bits (24..=26) auto-clears them immediately.
    bus.write32(0x2070_002C, 0x0700_0004);
    let after_rst = bus.read32(0x2070_002C);
    assert_eq!(after_rst & 0x0700_0000, 0, "SW reset bits must auto-clear");
    assert_ne!(after_rst & 0x02, 0);

    // Disabling both clock enable bits clears clock-stable.
    bus.write32(0x2070_002C, 0x00);
    assert_eq!(bus.read32(0x2070_002C) & 0x02, 0);

    // Issuing a command with no card reports ERR_INT (15) | CMD_TIMEOUT (16).
    bus.write32(0x2070_0008, 0x0000_01AA);
    bus.write32(0x2070_000C, 0x0802_0000);
    let sts = bus.read32(0x2070_0030);
    assert_ne!(sts & (1 << 15), 0);
    assert_ne!(sts & (1 << 16), 0);

    // INT_STATUS is W1C.
    bus.write32(0x2070_0030, (1 << 15) | (1 << 16));
    assert_eq!(bus.read32(0x2070_0030), 0);
}

#[test]
fn sdio0_sdma_cmd17_read_and_cmd24_write() {
    let mut bus = Sc6531eBus::new();
    bus.sdio.log_unhandled = false;

    // 4-sector (2 KiB) mock SD card image with distinct pattern in sector 0 & 1.
    let mut img = vec![0u8; 2048];
    img[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    img[510] = 0x55;
    img[511] = 0xAA;
    img[512..516].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    bus.sdio.load_image(img);

    // Card init quick check: CMD55 -> ACMD41 returns SDHC OCR ready.
    bus.write32(0x2070_0008, 0);
    bus.write32(0x2070_000C, 55 << 24);
    bus.write32(0x2070_0030, 0xFFFF_FFFF);
    bus.write32(0x2070_000C, 41 << 24);
    assert_eq!(bus.read32(0x2070_0010), 0xC0FF_8000);
    bus.write32(0x2070_0030, 0xFFFF_FFFF);

    // CMD17: read sector 0 into PSRAM 0x1400_1000 via SDMA.
    bus.write32(0x2070_0000, mem_map::PSRAM_ALIAS_BASE + 0x1000);
    bus.write32(0x2070_0004, (1 << 16) | 512);
    bus.write32(0x2070_0008, 0);
    bus.write32(0x2070_000C, 17 << 24);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x3);
    assert_eq!(bus.read32(0x2070_0010), 0x0000_0900);
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x1000), 0xDEAD_BEEF);
    assert_eq!(bus.read8(mem_map::PSRAM_ALIAS_BASE + 0x11FE), 0x55);
    assert_eq!(bus.read8(mem_map::PSRAM_ALIAS_BASE + 0x11FF), 0xAA);

    // CMD24: write 512 bytes from PSRAM 0x0400_2000 into sector 1.
    bus.write32(0x2070_0030, 0xFFFF_FFFF);
    bus.write32(mem_map::PSRAM_BASE + 0x2000, 0xCAFE_F00D);
    bus.write32(0x2070_0000, mem_map::PSRAM_BASE + 0x2000);
    bus.write32(0x2070_0004, (1 << 16) | 512);
    bus.write32(0x2070_0008, 1);
    bus.write32(0x2070_000C, 24 << 24);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x3);
    let img_ref = bus.sdio.image.as_ref().unwrap();
    assert_eq!(
        u32::from_le_bytes([img_ref[512], img_ref[513], img_ref[514], img_ref[515]]),
        0xCAFE_F00D
    );
}

#[test]
fn sdio0_cmd24_write_persists_to_backing_file() {
    let tmp_path = std::env::temp_dir().join(format!(
        "sc6531e_sdio_persist_{}.img",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp_path);
    std::fs::write(&tmp_path, vec![0u8; 2048]).expect("create temp sd image");

    let mut bus = Sc6531eBus::new();
    bus.sdio.log_unhandled = false;
    bus.sdio.load_image_file(&tmp_path).expect("load sd image file");

    // CMD24: write 512 bytes from PSRAM 0x0400_3000 to sector 2 (offset 1024).
    bus.write32(mem_map::PSRAM_BASE + 0x3000, 0x1357_9BDF);
    bus.write32(mem_map::PSRAM_BASE + 0x31FC, 0x2468_ACE0);
    bus.write32(0x2070_0000, mem_map::PSRAM_BASE + 0x3000);
    bus.write32(0x2070_0004, (1 << 16) | 512);
    bus.write32(0x2070_0008, 2);
    bus.write32(0x2070_000C, 24 << 24);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x3);

    // Read directly from disk before dropping `bus` to verify immediate persistence.
    let on_disk = std::fs::read(&tmp_path).expect("read temp sd image");
    assert_eq!(
        u32::from_le_bytes([on_disk[1024], on_disk[1025], on_disk[1026], on_disk[1027]]),
        0x1357_9BDF
    );
    assert_eq!(
        u32::from_le_bytes([on_disk[1532], on_disk[1533], on_disk[1534], on_disk[1535]]),
        0x2468_ACE0
    );
    // Neighboring sectors must remain untouched.
    assert_eq!(on_disk[0], 0);
    assert_eq!(on_disk[1536], 0);

    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn sdio0_stage2_irq_r1b_sdma_advance_4k_and_streaming_file() {
    use sc6531e_emu::periph::sdio::SDIO0_INTC1_BIT;

    let tmp_path = std::env::temp_dir().join(format!(
        "sc6531e_sdio_stream_{}.img",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp_path);
    // 1 MiB image: CSD v2 C_SIZE = (1 MiB / 512 KiB) - 1 = 1.
    let mut backing = vec![0u8; 1024 * 1024];
    backing[0..4].copy_from_slice(&0xAA55_1234u32.to_le_bytes());
    backing[1024..1028].copy_from_slice(&0x8765_4321u32.to_le_bytes());
    backing[3584..3588].copy_from_slice(&0x0F1E_2D3Cu32.to_le_bytes());
    std::fs::write(&tmp_path, &backing).expect("create temp stream image");

    let mut bus = Sc6531eBus::new();
    bus.sdio.log_unhandled = false;
    bus.sdio.load_image_file(&tmp_path).expect("open stream image");
    assert!(bus.sdio.has_card());
    assert!(bus.sdio.image.is_none(), "file-backed image must stream instead of buffering whole file");
    assert_eq!(bus.sdio.image_len(), Some(1024 * 1024));

    // Capabilities & max-current registers are readable without error.
    assert_eq!(bus.read32(0x2070_0040), 0);
    assert_eq!(bus.read32(0x2070_0048), 0);

    // Enable CMD_COMPLETE (bit 0) and XFER_COMPLETE (bit 1) IRQ signaling.
    bus.write32(0x2070_0034, 0x0000_0003);
    bus.write32(0x2070_0038, 0x0000_0003);
    assert_eq!(bus.intc1.irq_raw & (1 << SDIO0_INTC1_BIT), 0);

    // CMD55 -> SW_RST_CMD|SW_RST_DAT -> ACMD41 must preserve app_cmd latch.
    bus.write32(0x2070_0008, 0);
    bus.write32(0x2070_000C, 0x371A_0000);
    assert_ne!(bus.intc1.irq_raw & (1 << SDIO0_INTC1_BIT), 0, "SDIO0 must assert INTC1 bit 8");
    assert_eq!(bus.read32(0x2070_01FC), 1, "SLOT_INT_STATUS bit 0 must reflect active IRQ");
    bus.write32(0x2070_0030, 0x0000_0001); // W1C clears IRQ and slot status
    assert_eq!(bus.intc1.irq_raw & (1 << SDIO0_INTC1_BIT), 0);
    assert_eq!(bus.read32(0x2070_01FC), 0);

    bus.write32(0x2070_002C, 0x060E_4007); // SW_RST_CMD | SW_RST_DAT
    bus.write32(0x2070_0008, 0x40FF_8000);
    bus.write32(0x2070_000C, 0x2902_0000);
    assert_eq!(bus.read32(0x2070_0010), 0xC0FF_8000, "ACMD41 must survive host SW_RST_CMD");
    bus.write32(0x2070_0030, 0xFFFF_FFFF);

    // CMD9 computes C_SIZE from file_len (1 MiB -> c_size = 1 -> RESP1 = 0x100).
    bus.write32(0x2070_000C, 0x0909_0000);
    assert_eq!(bus.read32(0x2070_0014), 0x0000_0100);
    bus.write32(0x2070_0030, 0xFFFF_FFFF);

    // CMD7 (R1b) sets CMD_COMPLETE | XFER_COMPLETE and clears stale RESP1..3.
    bus.write32(0x2070_000C, 0x071B_0000);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x3);
    assert_eq!(bus.read32(0x2070_0014), 0);
    assert_eq!(bus.read32(0x2070_0018), 0);
    assert_eq!(bus.read32(0x2070_001C), 0);
    bus.write32(0x2070_0030, 0xFFFF_FFFF);

    // CMD18 multi-block streaming read with BLK_CNT_EN advances SDMA_ADDR and clears BLK_COUNT.
    bus.write32(0x2070_0000, mem_map::PSRAM_BASE + 0x5000);
    bus.write32(0x2070_0004, (4 << 16) | 0x7200); // 4 * 512 = 2048 bytes
    bus.write32(0x2070_0008, 0);
    bus.write32(0x2070_000C, 0x123A_0033); // CMD18, DMA_EN | BLK_CNT_EN | READ | MULTI
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x5000), 0xAA55_1234);
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x5400), 0x8765_4321);
    assert_eq!(bus.read32(0x2070_0000), mem_map::PSRAM_BASE + 0x5800);
    assert_eq!(bus.read32(0x2070_0004) >> 16, 0);
    bus.write32(0x2070_0030, 0xFFFF_FFFF);

    // CMD12 (R1b) sets CMD_COMPLETE | XFER_COMPLETE.
    bus.write32(0x2070_000C, 0x0C1B_0000);
    assert_eq!(bus.read32(0x2070_0030) & 0x3, 0x3);
    bus.write32(0x2070_0030, 0xFFFF_FFFF);

    // Bit-15 4 KiB block-size flag reads full 4096 bytes.
    bus.write32(0x2070_0000, mem_map::PSRAM_BASE + 0x6000);
    bus.write32(0x2070_0004, (1 << 16) | 0x8000); // 1 * 4096 bytes
    bus.write32(0x2070_0008, 0);
    bus.write32(0x2070_000C, 0x113A_0011);
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x6000), 0xAA55_1234);
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x6E00), 0x0F1E_2D3C);
    assert_eq!(bus.read32(0x2070_0000), mem_map::PSRAM_BASE + 0x7000);

    // SW_RST_ALL clears INT_STATUS and deasserts INTC1 bit 8.
    bus.write32(0x2070_002C, 0x0100_0000);
    assert_eq!(bus.read32(0x2070_0030), 0);
    assert_eq!(bus.intc1.irq_raw & (1 << SDIO0_INTC1_BIT), 0);

    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn zipdec_windowed_short_chunk_respects_5a_header_size() {
    use sc6531e_emu::periph::sprd_lzma_header_size;

    let mut hdr = vec![0x5Au8, 0, 0, 0, 1];
    hdr.extend_from_slice(&0x0488u64.to_le_bytes());
    assert_eq!(sprd_lzma_header_size(&hdr), Some(0x0488));
    assert_eq!(sprd_lzma_header_size(&hdr[..12]), None);

    let fw_path = "/home/amorphn/.gemini/antigravity/scratch/sc6531e-rtos-analysis-rockbox-nd-http/build/patched4mbNOUSE.bin";
    let Ok(fw) = std::fs::read(fw_path) else {
        return;
    };
    let mut bus = Sc6531eBus::new();
    bus.load_flash(&fw);
    bus.write32(0x20E0_000C, 0x0028_6008); // short 0x488-byte chunk
    bus.write32(0x20E0_0014, 0x2DC);
    bus.write32(0x20E0_001C, mem_map::SRAM_BASE + 0x40C);
    bus.write32(0x20E0_0020, 0x1000); // full 4 KiB buffer requested
    bus.write32(0x20E0_0024, 0);
    bus.write32(0x20E0_0010, mem_map::PSRAM_BASE + 0x003E_7400);
    bus.write32(0x20E0_0018, 0x400);
    bus.write32(0x20E0_0008, 0x1F00);
    bus.write32(0x20E0_0000, 0x05); // CTRL_START | CTRL_WINDOWED
    assert_eq!(
        bus.read32(0x20E0_0008) & 0x1F00_0000,
        0x0100_0000,
        "short 0x5A chunk must complete with INT_DONE (bit 24), not error bit 25"
    );
    assert_eq!(bus.read32(0x20E0_0030), 0x400);
    assert_eq!(bus.read32(mem_map::PSRAM_BASE + 0x003E_7400), u32::from_le_bytes(*b"Band"));
}

#[test]
fn gc9106_rddid_and_rdid4_readback() {
    let mut bus = Sc6531eBus::new();
    let cmd = 0x6000_0000u32;
    let dat = 0x6002_0000u32;

    for opcode in [0x04u16, 0xD3u16] {
        bus.write16(cmd, opcode);
        assert_eq!(bus.read16(dat), 0x00); // dummy
        assert_eq!(bus.read16(dat), 0x00); // ID1
        assert_eq!(bus.read16(dat), 0x91); // ID2
        assert_eq!(bus.read16(dat), 0x06); // ID3
        assert_eq!(bus.read16(dat), 0x00);
    }
}

#[test]
fn zipdec_sprd_lzma_decompress_and_status() {
    let mut bus = Sc6531eBus::new();

    // If the real SC6531E firmware dump + extracted reference are present on this
    // machine, verify byte-for-byte decompression of the actual 0x5A block at 0x342B9C.
    let flash_path = "/home/amorphn/original_firmware_backup/flash.bin";
    let ref_path =
        "/home/amorphn/.gemini/antigravity/scratch/sc6531e-rtos-analysis/extracted/psram_04000000.bin";
    if let (Ok(flash), Ok(expected)) = (std::fs::read(flash_path), std::fs::read(ref_path)) {
        bus.load_flash(&flash);
        bus.write32(0x20E0_000C, mem_map::NOR_ALIAS_BASE + 0x342B9C);
        bus.write32(0x20E0_0014, 0x0002_C59F);
        bus.write32(0x20E0_0010, mem_map::PSRAM_ALIAS_BASE + 0xBA4C);
        bus.write32(0x20E0_0018, expected.len() as u32);
        bus.write32(0x20E0_0008, 0x1F00); // clear INT_STS bits 28..24
        bus.write32(0x20E0_0000, 1); // START

        assert_eq!(bus.read32(0x20E0_0008) & 0x1F00_0000, 0x0100_0000);
        assert_eq!(bus.read32(0x20E0_0030), expected.len() as u32);

        let dst_off = 0xBA4C;
        assert_eq!(
            &bus.psram[dst_off..dst_off + expected.len()],
            expected.as_slice(),
            "decompressed SC6531E kernel must match reference byte-for-byte"
        );

        // Verify clearing INT_STS via 0x1F00 write.
        bus.write32(0x20E0_0008, 0x1F00);
        assert_eq!(bus.read32(0x20E0_0008) & 0x1F00_0000, 0);
    } else {
        // Fallback sanity test for CI/environments without the ROM dump.
        let src = vec![0x5Au8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        bus.load_bytes(mem_map::PSRAM_BASE, &src).unwrap();
        bus.write32(0x20E0_000C, mem_map::PSRAM_BASE);
        bus.write32(0x20E0_0014, src.len() as u32);
        bus.write32(0x20E0_0010, mem_map::PSRAM_BASE + 0x100);
        bus.write32(0x20E0_0018, 4);
        bus.write32(0x20E0_0000, 1);
        assert_eq!(bus.read32(0x20E0_0008) & 0x1F00_0000, 0x0100_0000);
        assert_eq!(bus.read32(0x20E0_0030), 4);
    }
}

#[test]
fn syst_value_debounce_and_pinmux_rw() {
    let mut bus = Sc6531eBus::new();

    // SYST_VALUE (0x8100_300C) must NOT change on back-to-back reads.
    let s0 = bus.read32(0x8100_300C);
    let s1 = bus.read32(0x8100_300C);
    assert_eq!(s0, s1);

    // Advances strictly when CPU cycles tick.
    bus.tick(bus.timer.syst_cycles_per_ms * 5);
    assert_eq!(bus.read32(0x8100_300C), s0 + 5);
    assert_eq!(bus.read32(0x8100_300C), s0 + 5);

    // Pinmux (0x8C00_0004) R/W readback without unhandled MMIO hit.
    bus.print_unhandled = false;
    bus.write32(0x8C00_0004, 0x0000_0043);
    assert_eq!(bus.read32(0x8C00_0004), 0x0000_0043);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn spi1_flush_status_bits_and_lcm_tx_to_gc9106() {
    let mut bus = Sc6531eBus::new();

    // SPI1/LCM flush status bits used by retris.bin (0x14008898..0x140088B4).
    assert_ne!(bus.read32(0x2080_0028) & (1 << 8), 0, "bit 8 TX_FIFO_REALLY_EMPTY");
    let sts3 = bus.read32(0x2080_0034);
    assert_ne!(sts3 & (1 << 7), 0, "bit 7 TX_FIFO_EMPTY");
    assert_eq!(sts3 & (1 << 8), 0, "bit 8 must be 0 (not busy)");

    // SPI1 (0x6900_0000) status bits used by retris.bin's spi_flush/spi_recv.
    assert_ne!(bus.read32(0x6900_0028) & (1 << 8), 0);
    let spi_sts2 = bus.read32(0x6900_0034);
    assert_ne!(spi_sts2 & (1 << 7), 0);
    assert_eq!(spi_sts2 & (1 << 8), 0);
    assert_eq!(spi_sts2 & (1 << 5), 0);

    // SPI1 TX command (bit 15 of +0x54 = 0) + data (bit 15 = 1) -> GC9106 pixel write.
    bus.write32(0x6900_0064, 0x2); // TX-only
    bus.write32(0x6900_0054, 0x0000); // cmd
    bus.write32(0x6900_0000, 0x2A);
    bus.write32(0x6900_0054, 0x8000); // data
    for b in [0u32, 0, 0, 0] {
        bus.write32(0x6900_0000, b);
    }
    bus.write32(0x6900_0054, 0x0000);
    bus.write32(0x6900_0000, 0x2B);
    bus.write32(0x6900_0054, 0x8000);
    for b in [0u32, 0, 0, 0] {
        bus.write32(0x6900_0000, b);
    }
    bus.write32(0x6900_0054, 0x0000);
    bus.write32(0x6900_0000, 0x2C);
    bus.write32(0x6900_0054, 0x8000);
    bus.write32(0x6900_0000, 0xF8);
    bus.write32(0x6900_0000, 0x00);
    assert_eq!(bus.display.gc9106.framebuffer[0], 0xF800);

    // Writing a 1x1 pixel through the LCM window updates GC9106 framebuffer.
    bus.write16(0x6000_0000, 0x2A);
    for b in [0u16, 0, 0, 0] {
        bus.write16(0x6002_0000, b);
    }
    bus.write16(0x6000_0000, 0x2B);
    for b in [0u16, 0, 0, 0] {
        bus.write16(0x6002_0000, b);
    }
    bus.write16(0x6000_0000, 0x2C);
    bus.write16(0x6002_0000, 0x07E0);
    assert_eq!(bus.display.gc9106.framebuffer[0], 0x07E0);
}

#[test]
fn usb_udc_rw_and_intc_stub() {
    let mut bus = Sc6531eBus::new();
    bus.print_unhandled = false;

    // USB/UDC (0x9000_0000..=0x9000_0FFF): enable bit and EP config persist across R/W.
    assert_eq!(bus.read32(0x9000_0000), 0);
    bus.write32(0x9000_0000, 0x0000_0002);
    let cur = bus.read32(0x9000_0000);
    bus.write32(0x9000_0000, cur | 0x01);
    assert_eq!(bus.read32(0x9000_0000), 0x0000_0003);

    bus.write32(0x9000_0100, 0x0004_0000);
    bus.write32(0x9000_014C, 0x0000_0200);
    bus.write32(0x9000_0028, 0x0000_000F);
    assert_eq!(bus.read32(0x9000_0100), 0x0004_0000);
    assert_eq!(bus.read32(0x9000_014C), 0x0000_0200);
    assert_eq!(bus.read32(0x9000_0028), 0x0000_000F);

    // INTC0/INTC1 (0x8000_0000..=0x8000_1FFF): raw starts at 0, enable mask is R/W.
    assert_eq!(bus.read32(0x8000_0004), 0);
    assert_eq!(bus.read32(0x8000_1004), 0);
    bus.write32(0x8000_1008, 0xFFFF_FFFF);
    assert_eq!(bus.read32(0x8000_1004), 0);
    assert_eq!(bus.read32(0x8000_1008), 0xFFFF_FFFF);

    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn intc0_irq_enable_dispatch_and_subs_pc_lr_4_return() {
    use sc6531e_emu::cpu::{Cpu, Cpsr, Mode};

    let mut bus = Sc6531eBus::new();
    let mut cpu = Cpu::new();

    // Put a NOP-like instruction in PSRAM at 0x0400_0100 (MOV r0, #1) and
    // an IRQ handler at NOR 0x0000_0018:
    //   0x0000_0018: MOV r4, #0x42   (0xE3A0_4042)
    //   0x0000_001C: SUBS PC, LR, #4 (0xE25E_F004)
    let mut flash = vec![0u8; 0x100];
    flash[0x18..0x1C].copy_from_slice(&0xE3A0_4042u32.to_le_bytes());
    flash[0x1C..0x20].copy_from_slice(&0xE25E_F004u32.to_le_bytes());
    bus.load_flash(&flash);
    bus.write32(mem_map::PSRAM_BASE + 0x100, 0xE3A0_0001);

    cpu.reset(mem_map::PSRAM_BASE + 0x100, mem_map::SRAM_RESET_SP);
    // Start with I=1 (masked) in SVC mode.
    assert!(cpu.cpsr.i());

    // Assert INTC0 IRQ bit 5 and enable it via MMIO.
    bus.intc0.set_irq(5, true);
    assert_eq!(bus.read32(0x8000_0004), 1 << 5, "IRQ_RAW");
    assert_eq!(bus.read32(0x8000_0000), 0, "IRQ_STS masked before enable");
    bus.write32(0x8000_0008, 1 << 5); // IRQ_EN
    assert_eq!(bus.read32(0x8000_0000), 1 << 5, "IRQ_STS asserted");
    assert!(bus.irq_pending());

    // While CPSR.I == 1, CPU must NOT take IRQ.
    cpu.step(&mut bus);
    assert_eq!(cpu.mode(), Mode::Supervisor);
    assert_eq!(cpu.pc(), mem_map::PSRAM_BASE + 0x104);

    // Unmask CPSR.I -> next step enters IRQ handler at 0x0000_0018.
    cpu.set_cpsr(Cpsr(Mode::Supervisor.bits() | Cpsr::F_BIT));
    let ret_pc = cpu.pc();
    cpu.step(&mut bus);
    assert_eq!(cpu.mode(), Mode::Irq);
    assert!(cpu.cpsr.i());
    assert_eq!(cpu.pc(), 0x0000_0018);
    assert_eq!(cpu.lr(), ret_pc + 4);

    // Clear the IRQ line inside the handler so we don't immediately re-enter on return.
    bus.write32(0x8000_000C, 1 << 5); // IRQ_DIS
    assert!(!bus.irq_pending());

    // Execute handler body and SUBS PC, LR, #4 return.
    cpu.step(&mut bus);
    assert_eq!(cpu.reg(4), 0x42);
    cpu.step(&mut bus);
    assert_eq!(cpu.mode(), Mode::Supervisor);
    assert!(!cpu.cpsr.i());
    assert_eq!(cpu.pc(), ret_pc);

    // Verify high-vector IRQ entry (CP15 c1.V = 1 -> 0xFFFF_0018).
    let cr = cpu.cp15.read(0, 1, 0, 0);
    cpu.cp15.write(0, 1, 0, 0, cr | (1 << 13));
    bus.write32(0x8000_0008, 1 << 5);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc(), 0xFFFF_0018);
    assert_eq!(cpu.mode(), Mode::Irq);
}

#[test]
fn sfc_status_and_zipdec_zero_srclen_windowed_mode() {
    let mut bus = Sc6531eBus::new();
    bus.print_unhandled = false;

    // SFC (0x20A0_0000): STATUS_IDLE always set, +0x200 flash-size R/W, SOFT_REQ/INT_CLR toggle done.
    assert_eq!(bus.read32(0x20A0_0010), 0x2);
    bus.write32(0x20A0_0200, 4);
    assert_eq!(bus.read32(0x20A0_0200), 4);
    bus.write32(0x20A0_0004, 1); // SOFT_REQ
    assert_eq!(bus.read32(0x20A0_0010), 0x3);
    bus.write32(0x20A0_000C, 1); // INT_CLR
    assert_eq!(bus.read32(0x20A0_0010), 0x2);

    // ZIPDEC with SRC_LEN == 0 (read until stream end) + CTRL_WINDOWED + IRQ line 45 (INTC1 bit 13).
    let src = vec![0x5Au8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    bus.load_bytes(mem_map::PSRAM_BASE, &src).unwrap();
    bus.write32(0x20E0_000C, mem_map::PSRAM_BASE);
    bus.write32(0x20E0_0014, 0); // SRC_LEN = 0 -> read until stream ends
    bus.write32(0x20E0_001C, mem_map::PSRAM_BASE + 0x200); // BUF_ADDR
    bus.write32(0x20E0_0020, 8); // BUF_LEN
    bus.write32(0x20E0_0024, 4); // WINDOW_OFF
    bus.write32(0x20E0_0010, mem_map::PSRAM_BASE + 0x300); // DST_ADDR
    bus.write32(0x20E0_0018, 4); // DST_LEN
    bus.write32(0x20E0_0008, 0x1F01); // enable bit 0 (done), clear raw
    bus.write32(0x20E0_0000, 0x05); // CTRL_START | CTRL_WINDOWED

    assert_eq!(bus.read32(0x20E0_0008) & (1 << 24), 1 << 24, "raw done bit");
    assert_eq!(bus.read32(0x20E0_0008) & (1 << 16), 1 << 16, "masked done bit");
    assert_eq!(bus.read32(0x20E0_0030), 4, "windowed slice length");
    assert_eq!(bus.read32(0x20E0_0004) & 1, 0, "CTRL readback clears START");
    assert_ne!(bus.intc1.irq_raw & (1 << 13), 0, "ZIPDEC asserts INTC1 bit 13 (IRQ 45)");

    // Clearing via bits 12..8 drops INTC1 bit 13.
    bus.write32(0x20E0_0008, 0x0101);
    assert_eq!(bus.intc1.irq_raw & (1 << 13), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn pmic_pwr_protect_cal_done_and_adc_handshake() {
    let mut bus = Sc6531eBus::new();

    // PWR_PROTECT (0x8200_1588) locked -> 0, unlocked with 0x6E7F -> 0x8000.
    bus.write32(0x8200_0008, 0x0588);
    assert_eq!(bus.read32(0x8200_000C), 0x0588_0000);
    bus.write16(0x8200_1588, 0x6E7F);
    bus.write32(0x8200_0008, 0x0588);
    assert_eq!(bus.read32(0x8200_000C), 0x0588_8000);

    // Real SC6531E SC1161 ID at 0x8200_1400 / 0x8200_1404 via indirect ADI read.
    bus.write32(0x8200_0008, 0x0400);
    assert_eq!(bus.read32(0x8200_000C), 0x0400_A000);
    bus.write32(0x8200_0008, 0x0404);
    assert_eq!(bus.read32(0x8200_000C), 0x0404_1161);

    // Slow-clock CAL_START -> CAL_DONE, CAL_CLR clears.
    bus.write16(0x8200_1084, 0x00FF);
    bus.write16(0x8200_1080, 1);
    bus.write32(0x8200_0008, 0x00A8);
    assert_eq!(bus.read32(0x8200_000C) & 0xFFFF, 1);
    bus.write16(0x8200_10A4, 1);
    bus.write32(0x8200_0008, 0x00A8);
    assert_eq!(bus.read32(0x8200_000C) & 0xFFFF, 0);

    // ADC channel 2 (VBAT ~4000 mV under itel i2163 NV cal) + ADC_CTRL on/start -> ADC_DONE = 1.
    bus.write16(0x8200_1304, 0x0062); // channel 2
    bus.write16(0x8200_1300, 0x0003); // ON | START
    bus.write32(0x8200_0008, 0x035C);
    assert_eq!(bus.read32(0x8200_000C) & 0xFFFF, 1);
    bus.write32(0x8200_0008, 0x034C);
    assert_eq!(bus.read32(0x8200_000C) & 0x0FFF, 3338);
    bus.write16(0x8200_1354, 1);
    bus.write32(0x8200_0008, 0x035C);
    assert_eq!(bus.read32(0x8200_000C) & 0xFFFF, 0);
}

#[test]
fn gpio_banks_dmsk_and_bus_monitor_rw() {
    let mut bus = Sc6531eBus::new();
    bus.print_unhandled = false;

    // GPIO bank 1 (0x8A00_0080): DMSK (+0x04), DIR (+0x08), DATA (+0x00).
    bus.write32(0x8A00_0084, 0x0020); // DMSK bit 5
    bus.write32(0x8A00_0088, 0x0020); // DIR output bit 5
    bus.write32(0x8A00_0080, 0x00FF); // DATA masked by DMSK
    assert_eq!(bus.read32(0x8A00_0084), 0x0020);
    assert_eq!(bus.read32(0x8A00_0088), 0x0020);
    assert_eq!(bus.read32(0x8A00_0080), 0x0020, "DATA must be masked by DMSK");

    // Rising-edge interrupt on pin 16 (bank 1, bit 0): IEV=1, IE=1, IC clears.
    bus.write32(0x8A00_0094, 0x0001); // IEV rising
    bus.write32(0x8A00_0098, 0x0001); // IE
    bus.gpio.set_input(16, true);
    assert_eq!(bus.read32(0x8A00_009C) & 1, 1, "RIS");
    assert_eq!(bus.read32(0x8A00_00A0) & 1, 1, "MIS");
    assert!(bus.gpio.irq_pending());
    bus.write32(0x8A00_00A4, 0x0001); // IC
    assert_eq!(bus.read32(0x8A00_009C) & 1, 0);
    assert!(!bus.gpio.irq_pending());

    // Bus Monitor (0x2040_0000): R/W backing storage.
    bus.write32(0x2040_0000, 0x1000_0001);
    assert_eq!(bus.read32(0x2040_0000), 0x1000_0001);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn dsp_boot_ack_mailbox_and_intc0_irq21() {
    let mut bus = Sc6531eBus::new();

    // flash.bin boot-ack handshake at 0x3000_0FE0 / 0x3000_0FE4.
    bus.write16(0x3000_0FE4, 0);
    assert_eq!(bus.read16(0x3000_0FE4), 0);
    bus.write16(0x3000_0FE0, 3);
    assert_eq!(bus.read16(0x3000_0FE4), 1, "DSP boot-ack must set +0xFE4 = 1");

    // Shared command mailbox: 0x3000_0002 always reports ACK_ALL (0x0007).
    assert_eq!(bus.read16(0x3000_0002), 0x0007);
    bus.write16(0x3000_0000, 0x0004); // CMD_START
    assert_eq!(bus.read32(0x8B00_0140) & (1 << 2), 1 << 2, "INT_BOOTED");
    assert_ne!(bus.intc0.irq_raw & (1 << 21), 0, "DSP asserts INTC0 bit 21");

    // Clearing via 0x8B00_0160 drops status and IRQ 21.
    bus.write32(0x8B00_0160, 1 << 2);
    assert_eq!(bus.read32(0x8B00_0140), 0);
    assert_eq!(bus.intc0.irq_raw & (1 << 21), 0);
}

#[test]
fn sc6531ba_dsp_shm_window_at_0x1000_0000() {
    let mut bus = Sc6531eBus::new();
    bus.set_chip(ChipVariant::Sc6531ba);

    // 16-bit boot-ack handshake through the SC6531BA DSP window.
    bus.write16(0x1000_0FE4, 0);
    assert_eq!(bus.read16(0x1000_0FE4), 0);
    bus.write16(0x1000_0FE0, 3);
    assert_eq!(bus.read16(0x1000_0FE4), 1);
    assert_eq!(bus.read16(0x1000_0002), ACK_ALL);

    // Other widths route to the same shared memory and update DSP IRQ 21.
    bus.write8(0x1000_0100, 0xA5);
    assert_eq!(bus.read8(0x1000_0100), 0xA5);
    bus.write32(0x1000_0000, CMD_START as u32);
    assert_eq!(bus.read32(0x8B00_0140) & (1 << 2), 1 << 2);
    assert_ne!(bus.intc0.irq_raw & (1 << 21), 0);
    assert_eq!(bus.read32(0x1000_0000) & 0xFFFF, CMD_START as u32);

    // SC6531E keeps 0x1000_0000 as NV/NOR alias rather than DSP.
    let mut e = Sc6531eBus::new();
    e.write16(0x1000_0FE4, 0);
    e.write16(0x1000_0FE0, 3);
    assert_ne!(e.read16(0x1000_0FE4), 1);
    e.write16(0x3000_0FE4, 0);
    e.write16(0x3000_0FE0, 3);
    assert_eq!(e.read16(0x3000_0FE4), 1);
    assert_ne!(e.read16(0x1000_0FE4), 1);
}

#[test]
fn pmic_eic_pbint_mask_trigger_clear_and_intc1_irq36() {
    let mut bus = Sc6531eBus::new();

    // Unmasked DMSK reads 0; arming bit 1 (PBINT) exposes cold-boot power key.
    assert_eq!(bus.read16(0x8200_1200), 0);
    bus.write16(0x8200_1204, 0x0002); // EIC_DMSK = PBINT
    assert_eq!(bus.read16(0x8200_1200), 0x0002, "PBINT asserted on cold boot");

    // Configure active-high trigger and enable on line 1 (PBINT) + ANA_INT_EIC (bit 5).
    bus.write16(0x8200_1214, 0x0002); // EIC_IEV = active high
    bus.write16(0x8200_1218, 0x0002); // EIC_IE = PBINT
    bus.write16(0x8200_1028, 1 << 5); // ANA_INT_EN = ANA_INT_EIC
    bus.write16(0x8200_1228, 0x0002); // EIC_TRIG = PBINT
    assert_eq!(bus.read16(0x8200_121C), 0x0002, "EIC_RIS latched");
    assert_eq!(bus.read16(0x8200_1220), 0x0002, "EIC_MIS active");
    assert_eq!(bus.read16(0x8200_1020), 1 << 5, "ANA_INT_STS bit 5 set");
    assert_ne!(bus.intc1.irq_raw & (1 << 4), 0, "PMIC asserts INTC1 bit 4 (IRQ 36)");

    // Clear via EIC_IC drops RIS/MIS/ANA_INT_STS and INTC1 bit 4.
    bus.write16(0x8200_1224, 0x0002); // EIC_IC = clear PBINT
    assert_eq!(bus.read16(0x8200_121C), 0);
    assert_eq!(bus.read16(0x8200_1220), 0);
    assert_eq!(bus.read16(0x8200_1020), 0);
    assert_eq!(bus.intc1.irq_raw & (1 << 4), 0);

    // Block reset (0x8200_1414 bit 3) clears EIC config registers.
    bus.write16(0x8200_1414, 1 << 3);
    assert_eq!(bus.read16(0x8200_1204), 0);
    assert_eq!(bus.read16(0x8200_1200), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn sfc_executes_jedec_id_status_and_nor_read() {
    let mut bus = Sc6531eBus::new();
    let mut flash = vec![0u8; 0x100];
    flash[0x20..0x24].copy_from_slice(b"DRPS");
    bus.load_flash(&flash);

    // JEDEC ID (0x9F): phase 0 writes 1 byte (0x9F), phase 1 reads 3 bytes MSB-aligned.
    bus.write32(0x20A0_0008, 1); // TBUF_CLR
    bus.write32(0x20A0_0040, 0x9F); // CMD[0]
    // TYPE_INFO[0]: phase 0 = valid(1) | len=1(0<<3) | write(0<<5) = 0x01
    //               phase 1 = valid(1) | len=3(2<<3) | read(1<<5)  = 0x31
    bus.write32(0x20A0_0070, 0x0000_3101);
    bus.write32(0x20A0_0004, 1); // SOFT_REQ
    assert_eq!(bus.read32(0x20A0_0010), 0x03, "STATUS idle | done");
    assert_eq!(bus.read32(0x20A0_0044), 0xEF40_1600, "JEDEC ID MSB-aligned");
    bus.write32(0x20A0_000C, 1); // INT_CLR
    assert_eq!(bus.read32(0x20A0_0010), 0x02, "STATUS idle only");

    // Chip 1 is unpopulated and returns 0.
    bus.write32(0x20A0_0020, 1);
    bus.write32(0x20A0_0040, 0x9F);
    bus.write32(0x20A0_0044, 0);
    bus.write32(0x20A0_0070, 0x0000_3101);
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read32(0x20A0_0044), 0);
    bus.write32(0x20A0_0020, 0);

    // NOR Read (0x03) at address 0x000020 returns "DRPS" MSB-aligned.
    bus.write32(0x20A0_0008, 1); // TBUF_CLR
    bus.write32(0x20A0_0040, 0x0300_0020); // 4-byte MSB-first write
    // phase 0: valid(1) | len=4(3<<3) | write(0<<5) | msb_first(1<<7) = 0x99
    // phase 1: valid(1) | len=4(3<<3) | read(1<<5) = 0x39
    bus.write32(0x20A0_0070, 0x0000_3999);
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read32(0x20A0_0044), 0x4452_5053, "NOR read MSB-aligned");

    // WREN (0x06) sets WEL bit (bit 1) in SR1 (0x05).
    bus.write32(0x20A0_0008, 1);
    bus.write32(0x20A0_0040, 0x06);
    bus.write32(0x20A0_0070, 0x01);
    bus.write32(0x20A0_0004, 1);
    bus.write32(0x20A0_0008, 1);
    bus.write32(0x20A0_0040, 0x05);
    bus.write32(0x20A0_0070, 0x0000_2101); // 1-byte read
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read32(0x20A0_0044), 0x0200_0000, "WEL bit set in SR1");
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn sfc_page_program_and_sector_erase() {
    let mut bus = Sc6531eBus::new();
    let flash = vec![0xFFu8; 0x2000];
    bus.load_flash(&flash);

    let wren = |b: &mut Sc6531eBus| {
        b.write32(0x20A0_0008, 1);
        b.write32(0x20A0_0040, 0x06);
        b.write32(0x20A0_0070, 0x01);
        b.write32(0x20A0_0004, 1);
    };

    // Program 0x12345678 at 0x001020 via WREN + 0x02.
    wren(&mut bus);
    bus.write32(0x20A0_0008, 1);
    bus.write32(0x20A0_0040, 0x0200_1020); // 4-byte MSB-first write (cmd + 24-bit addr)
    bus.write32(0x20A0_0044, 0x1234_5678); // 4-byte MSB-first data
    bus.write32(0x20A0_0070, 0x0000_9999);
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read8(0x001020), 0x12);
    assert_eq!(bus.read8(0x001021), 0x34);
    assert_eq!(bus.read8(0x001022), 0x56);
    assert_eq!(bus.read8(0x001023), 0x78);

    // Without WREN, subsequent program is ignored (WEL auto-cleared).
    bus.write32(0x20A0_0008, 1);
    bus.write32(0x20A0_0040, 0x0200_1020);
    bus.write32(0x20A0_0044, 0x0000_0000);
    bus.write32(0x20A0_0070, 0x0000_9999);
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read8(0x001020), 0x12, "WEL must auto-clear after program");

    // Re-program with WREN uses AND semantics (1->0 only).
    wren(&mut bus);
    bus.write32(0x20A0_0008, 1);
    bus.write32(0x20A0_0040, 0x0200_1020);
    bus.write32(0x20A0_0044, 0xF0FF_0F00);
    bus.write32(0x20A0_0070, 0x0000_9999);
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read8(0x001020), 0x12 & 0xF0);
    assert_eq!(bus.read8(0x001021), 0x34 & 0xFF);
    assert_eq!(bus.read8(0x001022), 0x56 & 0x0F);
    assert_eq!(bus.read8(0x001023), 0x00);

    // Sector erase (0x20) restores 4 KiB sector 0x001000..0x002000 to 0xFF.
    wren(&mut bus);
    bus.write32(0x20A0_0008, 1);
    bus.write32(0x20A0_0040, 0x2000_1020);
    bus.write32(0x20A0_0070, 0x99);
    bus.write32(0x20A0_0004, 1);
    assert_eq!(bus.read32(0x001020), 0xFFFF_FFFF);

    // Direct CPU XIP writes to NOR remain ignored.
    bus.write8(0x001020, 0x00);
    assert_eq!(bus.read8(0x001020), 0xFF);
}

#[test]
fn digital_eic_headset_default_high_and_intc0_irq11() {
    let mut bus = Sc6531eBus::new();

    // Unmasked DMSK reads 0; masking line 1 exposes active-low headset default high (unplugged).
    assert_eq!(bus.read32(0x8A00_1000), 0);
    bus.write32(0x8A00_1004, 1 << 1); // DMSK = headset line 1
    assert_eq!(bus.read32(0x8A00_1000), 1 << 1, "headset line defaults high");

    // Time debounce register round-trips.
    bus.write32(0x8A00_1044, 0xC8);
    assert_eq!(bus.read32(0x8A00_1044), 0xC8);

    // Active-high trigger on line 1 asserts RIS/MIS and INTC0 bit 11.
    bus.write32(0x8A00_1014, 1 << 1); // IEV = active high
    bus.write32(0x8A00_1018, 1 << 1); // IE = line 1
    bus.write32(0x8A00_1028, 1 << 1); // TRIG = line 1
    assert_eq!(bus.read32(0x8A00_101C), 1 << 1);
    assert_eq!(bus.read32(0x8A00_1020), 1 << 1);
    assert_ne!(bus.intc0.irq_raw & (1 << 11), 0, "Digital EIC asserts INTC0 bit 11");

    // Clear via IC drops RIS/MIS and INTC0 bit 11.
    bus.write32(0x8A00_1024, 1 << 1);
    assert_eq!(bus.read32(0x8A00_101C), 0);
    assert_eq!(bus.read32(0x8A00_1020), 0);
    assert_eq!(bus.intc0.irq_raw & (1 << 11), 0);

    // Plugging headset pulls line 1 low.
    bus.eic.set_headset_plugged(true);
    assert_eq!(bus.read32(0x8A00_1000), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn ahb_dma_regs_rw() {
    let mut bus = Sc6531eBus::new();
    bus.write32(0x2010_2050, 0x0000_0001);
    bus.write32(0x2010_2054, 0x0000_0002);
    assert_eq!(bus.read32(0x2010_2050), 0x0000_0001);
    assert_eq!(bus.read32(0x2010_2054), 0x0000_0002);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn aon_apb_power_domain_274_278_handshake() {
    let mut bus = Sc6531eBus::new();
    assert_eq!((bus.read32(0x8B00_0278) >> 10) & 0x1F, 0);
    bus.write32(0x8B00_0274, 1 << 25);
    assert_eq!((bus.read32(0x8B00_0278) >> 10) & 0x1F, 7);
    bus.write32(0x8B00_2274, 1 << 25); // CLR alias
    assert_eq!((bus.read32(0x8B00_0278) >> 10) & 0x1F, 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn aon_apb_ba_power_domain_274_278_handshake() {
    let mut bus = Sc6531eBus::new();
    bus.set_chip(ChipVariant::Sc6531ba);
    assert_eq!((bus.read32(0x8B00_0278) >> 8) & 0xF, 0);
    bus.write32(0x8B00_0274, 1 << 16);
    assert_eq!((bus.read32(0x8B00_0278) >> 8) & 0xF, 0xF);
    bus.write32(0x8B00_2274, 1 << 16); // CLR alias
    assert_eq!((bus.read32(0x8B00_0278) >> 8) & 0xF, 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn rf_8800_ready_and_afe_8d00_rw() {
    let mut bus = Sc6531eBus::new();
    bus.write32(0x8D00_0000, 0x0041_8020);
    assert_eq!(bus.read32(0x8D00_0000), 0x0041_8020);
    bus.write32(0x8800_2130, 0x0000_6400);
    bus.write32(0x8800_2134, 0x0000_0030);
    assert_eq!(bus.read32(0x8800_2130), 0x0000_6400);
    assert_eq!(bus.read32(0x8800_2134), 0x0000_0030);
    assert_eq!(
        bus.read32(0x8800_20E0) & ((1 << 28) | (1 << 24)),
        (1 << 28) | (1 << 24),
        "0x8800_20E0 bits 28 and 24 must read ready"
    );
    assert_ne!(bus.read32(0x8800_2038) & 1, 0, "0x8800_2038 bit 0 must read ready");
    assert_ne!(
        bus.read32(0x8800_20CC) & (1 << 16),
        0,
        "0x8800_20CC bit 16 must read ready"
    );
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn timer_and_syst_alarm_irqs_and_wfi_skip() {
    let mut bus = Sc6531eBus::new();

    // TIM2 (26 MHz, INTC0 bit 6): periodic countdown fires INT_RAW/INT_MASK and clears on INT_CLR.
    bus.intc0.write32(0x08, 1 << 6); // enable INTC0 bit 6
    bus.write32(0x8100_0040, 50); // LOAD = 50 ticks
    bus.write32(0x8100_004C, 1); // INT_EN
    bus.write32(0x8100_0048, 0xC0); // ENABLE | PERIODIC
    assert_eq!(bus.idle_skip_cycles(), 50 * 8);
    bus.tick(50 * 8);
    assert_eq!(bus.read32(0x8100_004C) & 0x06, 0x06, "TIM2 INT_RAW and INT_MASK set");
    assert_ne!(bus.intc0.irq_raw & (1 << 6), 0, "TIM2 asserts INTC0 bit 6");
    bus.write32(0x8100_004C, 0x09); // INT_EN | INT_CLR
    assert_eq!(bus.read32(0x8100_004C) & 0x06, 0);
    assert_eq!(bus.intc0.irq_raw & (1 << 6), 0);
    bus.write32(0x8100_0048, 0); // disable TIM2 before testing SYST idle skip

    // SYST alarm (1 kHz, INTC0 bit 24): fires when SYST_VALUE reaches SYST_ALARM, clears on CTRL bit 3.
    // Note: the earlier 400-cycle TIM2 tick left syst_accum = 400.
    bus.intc0.write32(0x08, 1 << 24);
    let now = bus.read32(0x8100_300C);
    bus.write32(0x8100_3000, now.wrapping_add(5)); // SYST_ALARM
    bus.write32(0x8100_3008, 1); // ALARM_EN
    assert_eq!(bus.idle_skip_cycles(), bus.timer.syst_cycles_per_ms * 5 - 400);
    bus.tick(bus.timer.syst_cycles_per_ms * 4);
    assert_eq!(bus.intc0.irq_raw & (1 << 24), 0);
    bus.tick(bus.timer.syst_cycles_per_ms);
    assert_ne!(bus.intc0.irq_raw & (1 << 24), 0, "SYST alarm asserts INTC0 bit 24");
    assert_eq!(bus.read32(0x8100_3004), 1);
    bus.write32(0x8100_3008, 0x09); // ALARM_EN | INT_CLR
    assert_eq!(bus.intc0.irq_raw & (1 << 24), 0);
    assert_eq!(bus.read32(0x8100_3004), 0);

    // WFI flag set by MCR p15, 0, r0, c7, c0, 4.
    let mut cpu = sc6531e_emu::cpu::Cpu::new();
    assert!(!cpu.cp15.take_wfi());
    cpu.cp15.write(0, 7, 0, 4, 0);
    assert!(cpu.cp15.take_wfi());
    assert!(!cpu.cp15.take_wfi());
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn aux_8200_30xx_and_sys_8f00_rw() {
    let mut bus = Sc6531eBus::new();
    bus.write32(0x8200_3000, 0x0000_0001);
    bus.write32(0x8200_3004, 0x0000_0002);
    bus.write32(0x8200_3010, 0x0000_9F00);
    bus.write32(0x8200_3018, 0x0000_0400);
    assert_eq!(bus.read32(0x8200_3000), 0x0000_0001);
    assert_eq!(bus.read32(0x8200_3004), 0x0000_0002);
    assert_eq!(bus.read32(0x8200_3010), 0x0000_9F00);
    assert_eq!(bus.read32(0x8200_3018), 0x0000_0400);

    bus.write32(0x8F00_0018, 0x0000_002D);
    assert_eq!(bus.read32(0x8F00_0018), 0x0000_002D);
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn pmic_rtc_set_time_alarm_and_intc1_irq36() {
    let mut bus = Sc6531eBus::new();

    // Default RTC date is 2023-01-01 (day 0x20D1) and spare is 0xBB00.
    assert_eq!(bus.read16(0x8200_118C), 0x20D1);
    assert_eq!(bus.read16(0x8200_11D0), 0xBB00);

    // Enable RTC interrupt enable mask (0xFF1F) and ANA_INT_RTC (bit 2).
    bus.write16(0x8200_11B0, 0xFF1F);
    bus.write16(0x8200_1028, 1 << 2);
    assert_eq!(bus.intc1.irq_raw & (1 << 4), 0);

    // Writing SET seconds/minutes/hours/days updates counters and latches bits [11:8].
    bus.write16(0x8200_1190, 30);
    bus.write16(0x8200_1194, 45);
    bus.write16(0x8200_1198, 12);
    bus.write16(0x8200_119C, 0x2100);
    assert_eq!(bus.read16(0x8200_1180), 30);
    assert_eq!(bus.read16(0x8200_1184), 45);
    assert_eq!(bus.read16(0x8200_1188), 12);
    assert_eq!(bus.read16(0x8200_118C), 0x2100);
    assert_eq!(bus.read16(0x8200_11B4) & 0x0F00, 0x0F00);
    assert_eq!(bus.read16(0x8200_1020) & (1 << 2), 1 << 2);
    assert_ne!(bus.intc1.irq_raw & (1 << 4), 0, "RTC asserts INTC1 bit 4 (IRQ 36)");

    // Clearing via RTC_INT_CLR (0x8200_11B8) drops status and INTC1 bit 4.
    bus.write16(0x8200_11B8, 0x0F00);
    assert_eq!(bus.read16(0x8200_11B4), 0);
    assert_eq!(bus.read16(0x8200_1020), 0);
    assert_eq!(bus.intc1.irq_raw & (1 << 4), 0);

    // Writing ALARM seconds/minutes/hours/days latches bits [15:12] and raises IRQ 36.
    bus.write16(0x8200_11A0, 10);
    bus.write16(0x8200_11A4, 20);
    bus.write16(0x8200_11A8, 6);
    bus.write16(0x8200_11AC, 0x2101);
    assert_eq!(bus.read16(0x8200_11B4) & 0xF000, 0xF000);
    assert_ne!(bus.intc1.irq_raw & (1 << 4), 0);
    bus.write16(0x8200_11B8, 0xF000);
    assert_eq!(bus.intc1.irq_raw & (1 << 4), 0);
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn syst_208mhz_ratio_matches_tim0_32k_tick() {
    let mut bus = Sc6531eBus::new();
    bus.timer.syst_cycles_per_ms = 208_000;
    bus.intc0.write32(0x08, 1 << 4); // enable TIM0 (INTC0 bit 4)
    bus.write32(0x8100_0000, 32); // 32 ticks @ 32.768 kHz (~0.98 ms)
    bus.write32(0x8100_000C, 1); // INT_EN
    bus.write32(0x8100_0008, 0x80); // ENABLE

    let s0 = bus.read32(0x8100_300C);
    let skip = bus.idle_skip_cycles();
    assert_eq!(skip, 32 * 6_348); // 203,136 CPU cycles
    bus.tick(skip);
    assert_ne!(bus.intc0.irq_raw & (1 << 4), 0, "TIM0 fires after 32 ticks");
    assert!(
        bus.read32(0x8100_300C).wrapping_sub(s0) <= 1,
        "SYST_VALUE must advance ~1 ms (not ~100 ms) per 1 ms TIM0 sleep"
    );
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn dsp_shm2_3010_handshake_on_aon_reset_release() {
    let mut bus = Sc6531eBus::new();

    // Before reset release, 0x3010_0320 reads 0 and supports normal R/W.
    assert_eq!(bus.read8(0x3010_0320), 0);
    bus.write32(0x3010_0000, 0x1234_5678);
    assert_eq!(bus.read32(0x3010_0000), 0x1234_5678);

    // AON_APB 0x8B00_1068/2068 bit 26 reset release arms the ready handshake,
    // which returns 1 on the first poll even if 0x3010_0320 was cleared right after.
    bus.write32(0x8B00_1068, 1 << 26);
    bus.write32(0x8B00_2068, 1 << 26);
    bus.write8(0x3010_0320, 0);
    assert_eq!(bus.read8(0x3010_0320), 1);

    // Acknowledging by writing 0 clears it cleanly and stays 0 until next release.
    bus.write8(0x3010_0320, 0);
    assert_eq!(bus.read8(0x3010_0320), 0);

    // IPC doorbell (0x8B00_0160 bit 13) raises CP_TX_ACK (bit 15 -> INTC0 bit 30)
    // and replies to vendor HCI 0xFCA1 with the 9-byte Command Complete echoing tx[5..7]
    // (raising CP_RX_READY bit 14 -> INTC0 bit 29).
    let hci_cmd = [0x01u8, 0xA1, 0xFC, 0x03, 0x00, 0x00, 0x01];
    for (i, &b) in hci_cmd.iter().enumerate() {
        bus.write8(0x3010_0400 + i as u32, b);
    }
    bus.write32(0x3010_03FC, hci_cmd.len() as u32);
    bus.write32(0x8B00_0160, 1 << 13);
    assert_ne!(bus.read32(0x8B00_0140) & (1 << 15), 0);
    assert_ne!(bus.intc0.irq_raw & (1 << 30), 0);
    assert_ne!(bus.read32(0x8B00_0140) & (1 << 14), 0);
    assert_ne!(bus.intc0.irq_raw & (1 << 29), 0);
    assert_eq!(bus.read32(0x3010_03F8), 9);
    let expected_evt = [0x04u8, 0x0E, 0x06, 0x01, 0xA1, 0xFC, 0x00, 0x00, 0x01];
    let got_evt: Vec<u8> = (0..9).map(|i| bus.read8(0x3010_05F4 + i)).collect();
    assert_eq!(got_evt, expected_evt);

    // Clear TX_ACK and RX_READY via 0x8B00_0160; ARM_RX_ACK (0x8B00_0160 bit 12) clears RX len.
    bus.write32(0x8B00_0160, (1 << 15) | (1 << 14));
    assert_eq!(bus.read32(0x8B00_0140) & ((1 << 15) | (1 << 14)), 0);
    assert_eq!(bus.intc0.irq_raw & ((1 << 30) | (1 << 29)), 0);
    bus.write32(0x8B00_0160, 1 << 12);
    assert_eq!(bus.read32(0x3010_03F8), 0);

    // Standard HCI Reset (0x0C03) gets the 7-byte Command Complete reply.
    let hci_reset = [0x01u8, 0x03, 0x0C, 0x00];
    for (i, &b) in hci_reset.iter().enumerate() {
        bus.write8(0x3010_0400 + i as u32, b);
    }
    bus.write32(0x3010_03FC, hci_reset.len() as u32);
    bus.write32(0x8B00_0160, 1 << 13);
    assert_eq!(bus.read32(0x3010_03F8), 7);
    let expected_reset = [0x04u8, 0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00];
    let got_reset: Vec<u8> = (0..7).map(|i| bus.read8(0x3010_05F4 + i)).collect();
    assert_eq!(got_reset, expected_reset);
    bus.write32(0x8B00_0160, (1 << 15) | (1 << 14) | (1 << 12));
    assert_eq!(bus.read32(0x3010_03F8), 0);
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn sim0_8900_and_aux_8a00_2000_rw() {
    let mut bus = Sc6531eBus::new();
    bus.write32(0x8900_0018, 0x0000_A003);
    assert_eq!(bus.read32(0x8900_0018), 0x0000_A003);
    bus.write32(0x8900_0020, 0x0000_0BA0);
    assert_eq!(bus.read32(0x8900_0020), 0x0000_0BA0);
    bus.write32(0x8A00_2038, 0x0000_9999);
    assert_eq!(bus.read32(0x8A00_2038), 0x0000_9999);
    bus.write32(0x8A00_200C, 0x0000_01A0);
    assert_eq!(bus.read32(0x8A00_200C), 0x0000_01A0);
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn lcdc_frame_end_irq_fires_intc0_bit22_and_clears() {
    let mut bus = Sc6531eBus::new();
    // Fresh LCDC keeps raw bit 0 readable as 1 for Stage 1 polling without raising INTC0.
    assert_eq!(bus.read32(0x20D0_011C) & 1, 1);
    assert_eq!(bus.intc0.irq_raw & (1 << 22), 0);

    // Enable LCDC frame-end IRQ (+0x110).
    bus.write32(0x20D0_0110, 1);
    assert_eq!(bus.read32(0x20D0_0118), 0);
    assert_eq!(bus.intc0.irq_raw & (1 << 22), 0);

    // Trigger refresh (CTRL +0x00 bit 3) -> asserts INTC0 bit 22 and masked status +0x118.
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.read32(0x20D0_0118) & 1, 1);
    assert_ne!(bus.intc0.irq_raw & (1 << 22), 0);

    // Clear via IRQ_CLR (+0x114) -> deasserts INTC0 bit 22.
    bus.write32(0x20D0_0114, 1);
    assert_eq!(bus.read32(0x20D0_0118), 0);
    assert_eq!(bus.intc0.irq_raw & (1 << 22), 0);
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn ahb_dma_pause_handshake_2010_1180() {
    let mut bus = Sc6531eBus::new();
    for ch_addr in [0x2010_1180u32, 0x2010_11C0, 0x2010_1200] {
        bus.write32(ch_addr, 1);
        assert_eq!(bus.read32(ch_addr), (1 << 16) | 1);
        bus.write32(ch_addr, 0);
        assert_eq!(bus.read32(ch_addr), 0);
    }
    assert_eq!(bus.unhandled_count(), 0);
}
#[test]
fn lcdc_osd1_rgb565_and_argb8888_partial_overlay() {
    let mut bus = Sc6531eBus::new();
    // Base full-screen OSD1 RGB565 frame at 0x0402_0000 (solid blue 0x001F).
    let base_565 = 0x0402_0000u32;
    for i in 0..(128 * 160) {
        bus.write16(base_565 + (i as u32) * 2, 0x001F);
    }
    bus.write32(0x20D0_0004, (160 << 16) | 128);
    bus.write32(0x20D0_0020, 0x0000_4250); // IMG0 disabled
    bus.write32(0x20D0_0050, 0x0000_4255); // OSD1 RGB565
    bus.write32(0x20D0_0054, base_565 >> 2);
    bus.write32(0x20D0_005C, (160 << 16) | 128);
    bus.write32(0x20D0_0060, 128);
    bus.write32(0x20D0_0064, 0);
    bus.write32(0x20D0_0068, 0xFF);
    // CAP block → stream the composed picture to the panel (fpdoom `lcdc_init`).
    bus.write32(0x20D0_00E0, 0x0000_0020);
    bus.write32(0x20D0_00E4, mem_map::SPI1_BASE >> 2);
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.display.gc9106.framebuffer[0], 0x001F);
    assert_eq!(bus.display.gc9106.framebuffer[128 * 50], 0x001F);

    // Partial 128×18 ARGB8888 overlay at 0x0404_0000. A refresh always composes a
    // full picture starting at bg_color (black), so pixels outside the overlay
    // rectangle become bg_color — the overlay no longer "preserves" old panel
    // content. MOCOR composes such partial overlays via CAP-to-memory commits
    // and streams only the finished composed buffer.
    let base_argb = 0x0404_0000u32;
    bus.write32(base_argb, 0x0000_0000);
    bus.write32(base_argb + 4, 0xFFFF_0000);
    bus.write32(0x20D0_0050, 0x0000_0031); // OSD1 ARGB8888
    bus.write32(0x20D0_0054, base_argb >> 2);
    bus.write32(0x20D0_005C, (18 << 16) | 128);
    bus.write32(0x20D0_0060, 128);
    bus.write32(0x20D0_0064, 0);
    bus.write32(0x20D0_0068, 0xFF);
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.display.gc9106.framebuffer[0], 0x0000, "outside rect -> bg_color");
    assert_eq!(bus.display.gc9106.framebuffer[1], 0xF800, "opaque red overlay dot");
    assert_eq!(bus.display.gc9106.framebuffer[128 * 50], 0x0000, "outside rect -> bg_color");
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn lcdc_img0_plus_osd1_capture_to_memory_and_panel_stream() {
    let mut bus = Sc6531eBus::new();
    // Wallpaper at IMG0 (0x040D_D400): solid green (0x07E0), img_ctrl = 0x4251.
    let wp = 0x040D_D400u32;
    for i in 0..(128 * 160) {
        bus.write16(wp + (i as u32) * 2, 0x07E0);
    }
    // Full-screen ARGB8888 text overlay at OSD1 (0x041F_6C00): (10,80) opaque white, rest transparent.
    let txt = 0x041F_6C00u32;
    for i in 0..(128 * 160) {
        bus.write32(txt + (i as u32) * 4, 0x0000_0000);
    }
    bus.write32(txt + ((80 * 128 + 10) * 4), 0xFFFF_FFFF);

    bus.write32(0x20D0_0004, (160 << 16) | 128);
    bus.write32(0x20D0_0020, 0x0000_4251);
    bus.write32(0x20D0_0024, wp >> 2);
    bus.write32(0x20D0_002C, (160 << 16) | 128);
    bus.write32(0x20D0_0030, 128);
    bus.write32(0x20D0_0050, 0x0000_0031);
    bus.write32(0x20D0_0054, txt >> 2);
    bus.write32(0x20D0_005C, (160 << 16) | 128);
    bus.write32(0x20D0_0060, 128);
    bus.write32(0x20D0_0064, 0);
    bus.write32(0x20D0_0068, 0xFF);

    // MOCOR composition: CAP → memory at 0x040D_3300 (CAP_CTRL = 0x55: enable, RGB565 fmt 2).
    let comp = 0x040D_3300u32;
    bus.write32(0x20D0_00E0, 0x0000_0055);
    bus.write32(0x20D0_00E4, comp >> 2);
    bus.write32(0x20D0_00E8, 0);
    bus.write32(0x20D0_00EC, (160 << 16) | 128);
    bus.write32(0x20D0_00F0, 128);
    bus.write32(0x20D0_0000, (1 << 3) | 1);

    // The capture commit writes the composed picture into memory and leaves the panel alone.
    assert_eq!(bus.display.gc9106.framebuffer[0], 0x0000, "capture must not touch the panel");
    assert_eq!(bus.read16(comp), 0x07E0, "wallpaper captured into memory");
    assert_eq!(bus.read16(comp + (80 * 128 + 10) * 2), 0xFFFF, "text captured into memory");

    // MOCOR stream commit: CAP → SPI1 TXD (CAP_CTRL = 0x34) paints the panel from
    // the composed buffer, presented as the RGB565 OSD1 layer (IMG0 disabled).
    bus.write32(0x20D0_00E0, 0x0000_0034);
    bus.write32(0x20D0_00E4, mem_map::SPI1_BASE >> 2);
    bus.write32(0x20D0_0020, 0x0000_4250); // IMG0 disabled
    bus.write32(0x20D0_0050, 0x0000_4255); // OSD1 RGB565 = composed buffer
    bus.write32(0x20D0_0054, comp >> 2);
    bus.write32(0x20D0_005C, (160 << 16) | 128);
    bus.write32(0x20D0_0060, 128);
    bus.write32(0x20D0_0064, 0);
    bus.write32(0x20D0_0068, 0xFF);
    bus.write32(0x20D0_0000, (1 << 3) | 1);

    assert_eq!(bus.display.gc9106.framebuffer[0], 0x07E0, "wallpaper streamed to panel");
    assert_eq!(bus.display.gc9106.framebuffer[80 * 128 + 10], 0xFFFF, "text streamed to panel");
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn lcdc_osd2_and_osd3_compose_and_flush_to_panel() {
    let mut bus = Sc6531eBus::new();
    let img0 = 0x040D_E600u32;
    let osd1 = 0x0420_5400u32;
    let osd2 = 0x0428_5300u32;
    let osd3 = 0x0428_7900u32;
    let comp = 0x040D_4500u32;

    // IMG0 (RGB565 128x160): solid dark blue (0x0010).
    for i in 0..(128 * 160) {
        bus.write16(img0 + (i as u32) * 2, 0x0010);
    }
    // OSD1 (ARGB8888 128x160): opaque red at (4,4), rest transparent.
    for i in 0..(128 * 160) {
        bus.write32(osd1 + (i as u32) * 4, 0x0000_0000);
    }
    bus.write32(osd1 + ((4 * 128 + 4) * 4), 0xFFFF_0000);

    // OSD2 (ARGB8888 128x18): opaque green at (4,4) (covers OSD1) and (8,4), rest transparent.
    for i in 0..(128 * 18) {
        bus.write32(osd2 + (i as u32) * 4, 0x0000_0000);
    }
    bus.write32(osd2 + ((4 * 128 + 4) * 4), 0xFF00_FF00);
    bus.write32(osd2 + ((4 * 128 + 8) * 4), 0xFF00_FF00);

    // OSD3 (ARGB8888 128x18): opaque white at (8,4) (covers OSD2), +0xC8 intentionally unwritten.
    for i in 0..(128 * 18) {
        bus.write32(osd3 + (i as u32) * 4, 0x0000_0000);
    }
    bus.write32(osd3 + ((4 * 128 + 8) * 4), 0xFFFF_FFFF);

    // Combined IMG0 + OSD1 + OSD2 + OSD3 composition (matches SC6531BA refresh #6).
    bus.write32(0x20D0_0004, (160 << 16) | 128);
    bus.write32(0x20D0_0020, 0x0000_4251);
    bus.write32(0x20D0_0024, img0 >> 2);
    bus.write32(0x20D0_002C, (160 << 16) | 128);
    bus.write32(0x20D0_0030, 128);

    bus.write32(0x20D0_0050, 0x0000_0031);
    bus.write32(0x20D0_0054, osd1 >> 2);
    bus.write32(0x20D0_005C, (160 << 16) | 128);
    bus.write32(0x20D0_0060, 128);
    bus.write32(0x20D0_0064, 0);
    bus.write32(0x20D0_0068, 0xFF);

    bus.write32(0x20D0_0080, 0x0000_0031);
    bus.write32(0x20D0_0084, osd2 >> 2);
    bus.write32(0x20D0_008C, (18 << 16) | 128);
    bus.write32(0x20D0_0090, 128);
    bus.write32(0x20D0_0094, 0);
    bus.write32(0x20D0_0098, 0xFF);

    bus.write32(0x20D0_00B0, 0x0000_0031);
    bus.write32(0x20D0_00B4, osd3 >> 2);
    bus.write32(0x20D0_00BC, (18 << 16) | 128);
    bus.write32(0x20D0_00C0, 128);
    bus.write32(0x20D0_00C4, 0);
    // Note: 0x20D0_00C8 is left unwritten to assert default alpha 0xFF.

    bus.write32(0x20D0_00E0, 0x0000_0055);
    bus.write32(0x20D0_00E4, comp >> 2);
    bus.write32(0x20D0_00E8, 0);
    bus.write32(0x20D0_00EC, (160 << 16) | 128);
    bus.write32(0x20D0_00F0, 128);
    bus.write32(0x20D0_0000, (1 << 3) | 1);

    assert_eq!(bus.read16(comp), 0x0010, "IMG0 base preserved");
    assert_eq!(bus.read16(comp + (4 * 128 + 4) * 2), 0x07E0, "OSD2 beats OSD1");
    assert_eq!(
        bus.read16(comp + (4 * 128 + 8) * 2),
        0xFFFF,
        "OSD3 beats OSD2 with default alpha 0xFF"
    );

    // OSD2-only RGB565 flush to LCM window (matches SC6531BA refreshes #3/#5/#11/#13).
    bus.write32(0x20D0_0020, 0x0000_4250);
    bus.write32(0x20D0_0050, 0x0000_0030);
    bus.write32(0x20D0_00B0, 0x0000_0030);
    bus.write32(0x20D0_0080, 0x0000_0255);
    bus.write32(0x20D0_0084, comp >> 2);
    bus.write32(0x20D0_008C, (160 << 16) | 128);
    bus.write32(0x20D0_0090, 128);
    bus.write32(0x20D0_0094, 0);
    bus.write32(0x20D0_0098, 0xFF);
    bus.write32(0x20D0_00E0, 0x0000_00B4);
    bus.write32(0x20D0_00E4, 0x6002_0000 >> 2);
    bus.write32(0x20D0_0000, (1 << 3) | 1);

    assert_eq!(bus.display.gc9106.framebuffer[0], 0x0010);
    assert_eq!(bus.display.gc9106.framebuffer[4 * 128 + 4], 0x07E0);
    assert_eq!(bus.display.gc9106.framebuffer[4 * 128 + 8], 0xFFFF);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn keypad_irq_asserts_intc0_bit12_and_clears() {
    let mut bus = Sc6531eBus::new();
    // Enable keypad press+release interrupts (bits 0 and 4).
    bus.write32(0x8700_0004, (1 << 0) | (1 << 4));
    assert_eq!(bus.intc0.irq_raw & (1 << 12), 0);

    // Press -> raises KPD_INT_RAW/MASK and INTC0 bit 12.
    bus.set_key(0x11, true);
    assert_ne!(bus.read32(0x8700_000C) & (1 << 0), 0);
    assert_ne!(bus.intc0.irq_raw & (1 << 12), 0);

    // Release queues behind press; clearing press advances to release (still asserting IRQ 12).
    bus.set_key(0x11, false);
    bus.write32(0x8700_0010, 1 << 0);
    assert_ne!(bus.read32(0x8700_000C) & (1 << 4), 0);
    assert_ne!(bus.intc0.irq_raw & (1 << 12), 0);

    // Clearing release empties queue and deasserts INTC0 bit 12.
    bus.write32(0x8700_0010, 1 << 4);
    assert_eq!(bus.read32(0x8700_000C), 0);
    assert_eq!(bus.intc0.irq_raw & (1 << 12), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn keypad_fpmenu_tap_queue_survives_fast_repeats() {
    // Stage 1 regression: `fpmenu`/`fpdoom` poll `sys_event` at frame granularity
    // (`syscode.c:670` reads INT_RAW, then writes INT_CLR=0xfff, then decodes
    // KEY_STATUS), while the GUI injects zero-gap press+release taps. A second
    // tap of the same key must NOT coalesce into (and be lost inside) the first
    // tap's still-latched raw bits; each tap has to survive until acknowledged.
    let mut bus = Sc6531eBus::new();

    // Tap 1: press + immediate release (KeySensitivity::TapOnly pattern).
    bus.set_key(key_code::DOWN, true);
    bus.set_key(key_code::DOWN, false);
    assert_eq!(bus.read32(0x8700_0008), (1 << 0) | (1 << 4));

    // Tap 2: same key again before any consumer drained tap 1.
    bus.set_key(key_code::DOWN, true);
    bus.set_key(key_code::DOWN, false);
    // Raw stays 0x11 (bits idempotent) but the second tap is now queued behind it.
    assert_eq!(bus.read32(0x8700_0008), (1 << 0) | (1 << 4));
    assert_eq!(bus.read32(0x8700_002C) & 0xFF, key_code::DOWN as u32);

    // fpmenu's `sys_event` acknowledges everything with INT_CLR=0xfff...
    bus.write32(0x8700_0010, 0x0FFF);
    // ...which re-latches the queued tap 2 press instead of dropping it.
    assert_eq!(
        bus.read32(0x8700_0008),
        1 << 0,
        "queued tap-2 press must re-latch after INT_CLR"
    );
    assert_eq!(bus.read32(0x8700_002C) & 0xFF, key_code::DOWN as u32);

    // fpmenu consumes tap 2's press, then its release re-latches on the next ack.
    bus.write32(0x8700_0010, 0x0FFF);
    assert_eq!(
        bus.read32(0x8700_0008),
        1 << 4,
        "queued tap-2 release must re-latch after INT_CLR"
    );
    // Third ack drains the queue completely.
    bus.write32(0x8700_0010, 0x0FFF);
    assert_eq!(bus.read32(0x8700_0008), 0);
    assert_eq!(bus.read32(0x8700_000C), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn sc6531ba_keymap_matches_firmware_matrix_table() {
    use sc6531e_emu::periph::keypad::key_code_ba;

    let mut bus = Sc6531eBus::new();
    bus.set_chip(ChipVariant::Sc6531ba);
    // Enable slot 0 press+release IRQs.
    bus.write32(0x8700_0004, (1 << 0) | (1 << 4));

    let cases = [
        (key_code::LSOFT, key_code_ba::LSOFT, 0x20u8),   // rc(0, 2) -> 0x08
        (key_code::RSOFT, key_code_ba::RSOFT, 0x40),     // rc(0, 4) -> 0x09
        (key_code::DIAL, key_code_ba::DIAL, 0x31),       // rc(1, 3) -> 0x01
        (key_code::UP, key_code_ba::UP, 0x10),           // rc(0, 1) -> 0x04
        (key_code::DOWN, key_code_ba::DOWN, 0x01),       // rc(1, 0) -> 0x05
        (key_code::LEFT, key_code_ba::LEFT, 0x11),       // rc(1, 1) -> 0x06
        (key_code::RIGHT, key_code_ba::RIGHT, 0x41),     // rc(1, 4) -> 0x07
        (key_code::CENTER, key_code_ba::CENTER, 0x00),   // rc(0, 0) -> 0x0D
        (key_code::DIGIT_0, key_code_ba::DIGIT_0, 0x03), // rc(3, 0) -> 0x30
        (key_code::DIGIT_9, key_code_ba::DIGIT_9, 0x14), // rc(4, 1) -> 0x39
        (key_code::STAR, key_code_ba::STAR, 0x02),       // rc(2, 0) -> 0x2A
        (key_code::HASH, key_code_ba::HASH, 0x04),       // rc(4, 0) -> 0x23
    ];
    for (canonical, ba_const, expected_byte) in cases {
        assert_eq!(ba_const, expected_byte);
        bus.set_key(canonical, true);
        assert_eq!((bus.read32(0x8700_002C) & 0xFF) as u8, expected_byte);
        assert_ne!(bus.intc0.irq_raw & (1 << 12), 0);
        bus.write32(0x8700_0010, 1 << 0);
        bus.set_key(canonical, false);
        bus.write32(0x8700_0010, 1 << 4);
        assert_eq!(bus.intc0.irq_raw & (1 << 12), 0);
    }

    // SC6531E stays completely unchanged.
    let mut e = Sc6531eBus::new();
    e.set_key(key_code::RSOFT, true);
    assert_eq!((e.read32(0x8700_002C) & 0xFF) as u8, key_code::RSOFT);
    e.set_key(key_code::RSOFT, false);
}

#[test]
fn picture_ctrl_done_stream_ready_and_busy() {
    let mut bus = Sc6531eBus::new();
    // Driver opens the table file with CTRL=0x19 and waits for bit 7 (CTRL_DONE).
    bus.write32(0x2020_0000, 0x0000_0019);
    assert_eq!(bus.read32(0x2020_0000) & 0x80, 0x80);
    assert_eq!(bus.read32(0x2020_0000) & 0xFF, 0x99);
    // Closing with CTRL=9 keeps DONE readable.
    bus.write32(0x2020_0000, 0x0000_0009);
    assert_eq!(bus.read32(0x2020_0000) & 0x80, 0x80);

    // Decoder STREAM_STATE reports STREAM_READY (bit 31); BUSY reads 0.
    assert_ne!(bus.read32(0x2021_0418) & (1 << 31), 0);
    assert_eq!(bus.read32(0x2020_0068) & 1, 0);

    // Plain register / symbol RAM storage round-trips.
    bus.write32(0x2020_000C, 0x00A0_0080);
    assert_eq!(bus.read32(0x2020_000C), 0x00A0_0080);
    bus.write32(0x2020_2000, 0x1234_5678);
    assert_eq!(bus.read32(0x2020_2000), 0x1234_5678);

    // Table upload + quant-table register writes are plain stores.
    bus.write32(0x2020_0300, 0xABCD_EF01);
    assert_eq!(bus.read32(0x2020_0300), 0xABCD_EF01);

    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn picture_band_progress_sel_done_and_decode_ok() {
    let mut bus = Sc6531eBus::new();
    // GRID: 2 MCUs per row, 3 rows (6 total); MCU_COUNT / DECODE set as driver does.
    bus.write32(0x2021_0004, 0x0000_3002);
    assert_eq!(bus.read32(0x2021_1808), 0, "PROGRESS starts at 0");

    for band in 1..=3u32 {
        bus.write32(0x2021_180C, 2); // BAND_MCUS: one MCU row
        bus.write32(0x2021_1818, 1); // BAND_START
        assert_eq!(
            bus.read32(0x2021_1808),
            (band << 16) | 0,
            "PROGRESS advances one MCU row per band"
        );
        bus.write32(0x2021_0800, 1); // DECODE start
        assert_eq!(bus.read32(0x2021_0800) & (1 << 30), 0, "DECODE_BAD clear");
    }

    // BAND_SEL sets SEL_DONE (bit 2) once every MCU is decoded.
    assert_eq!(bus.read32(0x2021_1810) & 4, 4);
    // Writing a buffer-select value keeps SEL_DONE as a read-side status.
    bus.write32(0x2021_1810, 1);
    assert_eq!(bus.read32(0x2021_1810) & 3, 1);
    assert_eq!(bus.read32(0x2021_1810) & 4, 4);

    // A fresh stream (STREAM_WORDS bit 31) clears PROGRESS and SEL_DONE.
    bus.write32(0x2021_0404, 0x8000_0000);
    assert_eq!(bus.read32(0x2021_1808), 0);
    assert_eq!(bus.read32(0x2021_1810) & 4, 0);

    // BAND_MCUS smaller than a full row (< cols) still advances and raises INT_BAND.
    bus.write32(0x2020_0028, 1 << 9); // clear INT_BAND
    bus.write32(0x2021_180C, 1); // cols = 2, asked = 1
    bus.write32(0x2021_1818, 1);
    assert_eq!(bus.read32(0x2021_1808), 1);
    assert_ne!(bus.read32(0x2020_0020) & (1 << 9), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn picture_int_status_enable_clear_drives_intc1_bit6() {
    let mut bus = Sc6531eBus::new();
    bus.write32(0x2021_0004, 0x0000_1001); // 1x1 MCU
    bus.write32(0x2021_180C, 1);

    // Band completion raises INT_BAND (bit 9), but INTC1 stays quiet until enabled.
    bus.write32(0x2021_1818, 1);
    assert_ne!(bus.read32(0x2020_0020) & (1 << 9), 0);
    assert_eq!(bus.intc1.irq_raw & (1 << 6), 0);

    // Enabling the mask on INTC1 (bit 6 = line 38) surfaces the pending interrupt.
    bus.write32(0x2020_0024, 1 << 9);
    assert_eq!(bus.read32(0x2020_0024), 1 << 9);
    assert_ne!(bus.intc1.irq_raw & (1 << 6), 0);

    // INT_CLR is write-1-to-clear and drops the line.
    bus.write32(0x2020_0028, 1 << 9);
    assert_eq!(bus.read32(0x2020_0020) & (1 << 9), 0);
    assert_eq!(bus.intc1.irq_raw & (1 << 6), 0);

    // Disabling INT_EN keeps future raw bits from reaching INTC1.
    bus.write32(0x2020_0024, 0);
    bus.write32(0x2021_0404, 0x8000_0000); // new stream clears decoder state
    bus.write32(0x2021_1818, 1);
    assert_ne!(bus.read32(0x2020_0020) & (1 << 9), 0);
    assert_eq!(bus.intc1.irq_raw & (1 << 6), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn picture_convert_start_clears_bit_raises_irq_and_updates_lines() {
    let mut bus = Sc6531eBus::new();
    // Converter enabled (CTRL bit 1), full-frame conversion to 128x160.
    bus.write32(0x2020_0000, 1 << 1);
    bus.write32(0x2020_0010, 0x00A0_0080); // OUT_SIZE: height 0xA0 in bits 16..28
    bus.write32(0x2020_0130, 1); // CONVERT_START
    assert_eq!(bus.read32(0x2020_0130) & 1, 0, "start bit clears itself");
    assert_ne!(bus.read32(0x2020_0020) & (1 << 4), 0, "INT_CONVERTED raised");
    assert_eq!(bus.read32(0x2020_013C) >> 16, 0xA0, "LINES reports written lines");

    // Clear + reset converter via AHB syscon 0x20501040 RESET_CONVERTER (bits 2..1).
    bus.write32(0x2050_1040, 3 << 1);
    assert_eq!(bus.read32(0x2020_013C) >> 16, 0);
    assert_eq!(bus.read32(0x2020_0130), 0);
    assert_eq!(bus.read32(0x2020_0020) & (1 << 4), 0);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn picture_decodes_hw_jpeg_422_and_converts_ycbcr_to_rgb565() {
    let mut bus = Sc6531eBus::new();
    let y_buf = 0x041E_F600u32;
    let c_buf = 0x041F_4600u32;
    let scan_buf = 0x041F_9700u32;

    // Minimal 16x8 (1 MCU, kind=3 = 4:2:2: 2 Y blocks + 1 Cb + 1 Cr) solid color:
    // Y DC = +16 (q=1 -> +16 -> spatial ~128 + 16/8 = 130)
    // Cb DC = -128 (q=1 -> -128 -> spatial ~128 - 16 = 112)
    // Cr DC = +256 (q=1 -> +256 -> spatial ~128 + 32 = 160 -> reddish tint)
    // Using a 1-bit Huffman code (0) for symbol 0 (EOB/diff=0) and 2-bit (10) for symbol 8 (8-bit DC) / 3-bit (110) for symbol 9 (9-bit DC):
    // Even simpler: use 1-bit (0) = sym 0, 2-bit (10) = sym 1..wait keep canonical JPEG codes (no all-1s):
    //   len 2: codes 00, 01, 10 -> DC symbols 0, 8, 9 (place 0, 1, 2)
    //   len 1: code 0 -> AC EOB (sym 0)
    // Wait: dc_place(2) = min(2,12) = 2, so put DC len=1 code 0 -> sym 0, len=2 code 10 -> sym 5? Let's encode exact solid red:
    //   Use standard JPEG DC/AC simple canonical tables via Spreadtrum registers:
    //   DC luma/chroma: len 1 valid=0x8000, last=0 -> sym[dc_place(1)=0] = 0 (diff 0)
    //                   len 2 valid=0xC000, last=2 -> codes 10 (sym 8) -> place(2)=2 -> diff in [-255..-128] or [128..255]
    //                   Wait: code_ranges len 1: first=0, last=0 (count 1, sym[0]=0), next first=(0+1)<<1=2 (0b10).
    //                   len 2: first=2, last=2 (count 1, sym[2]=8).
    //   AC luma/chroma: len 1: first=0, last=0 (count 1, sym[0]=0x00 EOB).
    // Set quant table 0 and 1 entry 0 (DC) = 1.
    bus.write32(0x2020_0300, 1); // QTAB 0[0] = 1
    bus.write32(0x2020_0380, 1); // QTAB 1[0] = 1

    // SYMBOLS: bits [7:0]=AC luma, [15:8]=AC chroma, [23:16]=DC luma, [31:24]=DC chroma.
    // dc_place(1)=0 -> sym 0 (diff 0); dc_place(2)=2 -> sym 8 (8-bit diff).
    bus.write32(0x2020_2000 + 0 * 4, 0x0000_0000);
    bus.write32(0x2020_2000 + 2 * 4, 0x0808_0000);

    // DC_LENGTHS: luma (hi16) and chroma (lo16) both have len 1 and len 2 (0xC000).
    bus.write32(0x2021_0884, 0xC000_C000);
    bus.write32(0x2021_088C + 0 * 4, 0); // DC luma len 1 last = 0
    bus.write32(0x2021_088C + 1 * 4, 2); // DC luma len 2 last = 2 (0b10)
    bus.write32(0x2021_08CC + 0 * 4, 0); // DC chroma len 1 last = 0
    bus.write32(0x2021_08CC + 1 * 4, 2); // DC chroma len 2 last = 2 (0b10)

    // AC_LENGTHS: luma (hi16) and chroma (lo16) both have len 1 only (0x8000).
    bus.write32(0x2021_0888, 0x8000_8000);
    bus.write32(0x2021_090C, 0); // AC luma len 1: last=0, place=0
    bus.write32(0x2021_094C, 0); // AC chroma len 1: last=0, place=0

    // Bitstream for 1 MCU (Y0, Y1, Cb, Cr):
    //   Y0: DC sym 8 = 10, diff +255 = 11111111, AC EOB = 0  (11 bits)
    //   Y1: DC sym 0 = 0 (pred stays +255), AC EOB = 0       (2 bits)
    //   Cb: DC sym 8 = 10, diff -255 = 00000000, AC EOB = 0  (11 bits)
    //   Cr: DC sym 8 = 10, diff +255 = 11111111, AC EOB = 0  (11 bits)
    // Total = 35 bits, padded with 1s to 40 bits (5 bytes), + EOI (FF D9):
    let bits = "1011111111000100000000001011111111011111";
    let mut stream = Vec::new();
    for chunk in bits.as_bytes().chunks(8) {
        let mut b = 0u8;
        for &ch in chunk {
            b = (b << 1) | u8::from(ch == b'1');
        }
        stream.push(b);
        if b == 0xFF {
            stream.push(0x00);
        }
    }
    stream.extend_from_slice(&[0xFF, 0xD9]);
    while stream.len() % 4 != 0 {
        stream.push(0);
    }
    for (i, &b) in stream.iter().enumerate() {
        bus.write8(scan_buf + i as u32, b);
    }

    // Program decoder & run 1 band (16x8, kind=3).
    bus.write32(0x2020_000C, (8 << 16) | 16); // SIZE = 16x8
    bus.write32(0x2020_0040, y_buf);
    bus.write32(0x2020_0044, c_buf);
    bus.write32(0x2020_0050, scan_buf);
    bus.write32(0x2020_0024, 0xFFFF); // INT_EN
    bus.write32(0x2021_0004, (3 << 24) | (1 << 12) | 1); // 1x1 MCU, kind=3 (4:2:2)
    bus.write32(0x2021_0880, 0x0003_FFFF); // NO_RESTART
    bus.write32(0x2021_087C, 1); // MCU_COUNT = 1
    bus.write32(0x2021_180C, 1); // BAND_MCUS = 1
    bus.write32(0x2021_1810, 1); // BAND_SEL = pair 1
    bus.write32(0x2021_0400, (1 << 31) | (stream.len() as u32 / 4)); // START (feed bitstream)
    bus.write32(0x2021_0800, 1); // DECODE = 1
    bus.write32(0x2021_1818, 1); // BAND_START = 1

    assert_eq!(bus.read32(0x2020_0020) & (1 << 9), 1 << 9, "INT_BAND raised");
    assert_eq!(bus.read32(0x2021_1810) & 4, 4, "SEL_DONE set");
    // Expected spatial values: Y=128 + 255/8 = 160, Cb=128 - 255/8 = 96, Cr=128 + 255/8 = 160.
    let y0 = bus.read8(y_buf);
    let cb0 = bus.read8(c_buf);
    let cr0 = bus.read8(c_buf + 1);
    assert!((158..=162).contains(&y0), "unexpected Y={y0}");
    assert!((94..=98).contains(&cb0), "unexpected Cb={cb0}");
    assert!((158..=162).contains(&cr0), "unexpected Cr={cr0}");

    // Now convert YCbCr 4:2:2 -> RGB565 into SCAN (0x041F_9700).
    bus.write32(0x2020_0000, 1 << 1); // CTRL_CONVERT
    bus.write32(0x2020_0008, 0x0002); // YCbCr 4:2:2 (0) -> RGB565 (2)
    bus.write32(0x2020_0010, (8 << 16) | 16); // OUT_SIZE = 16x8
    bus.write32(0x2020_0130, 1); // CONVERT_START

    let rgb = bus.read16(scan_buf);
    let r = (rgb >> 11) & 0x1F;
    let g = (rgb >> 5) & 0x3F;
    let b = rgb & 0x1F;
    assert!(r > g / 2 && r > b, "expected warm reddish RGB565, got 0x{rgb:04X} (r={r} g={g} b={b})");
    assert_eq!(bus.picture.decode_count, 1);
    assert_eq!(bus.picture.convert_count, 1);
    assert_eq!(bus.unhandled_count(), 0);
}

#[test]
fn qvga_dynamic_panel_switches_on_disp_size_not_pitch() {
    let mut bus = Sc6531eBus::new();
    let fb_src = 0x0410_0000u32;

    // A partial 128x160 refresh with wide pitch (240) must NOT flip to QVGA.
    bus.write32(0x20D0_0004, (160 << 16) | 128);
    bus.write32(0x20D0_0020, 0x0000_4251);
    bus.write32(0x20D0_0024, fb_src >> 2);
    bus.write32(0x20D0_002C, (160 << 16) | 128);
    bus.write32(0x20D0_0030, 240);
    bus.write32(0x20D0_00E0, 0x0000_0034);
    bus.write32(0x20D0_00E4, 0x6002_0000 >> 2);
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.display.gc9106.fb_width, 128);
    assert_eq!(bus.display.gc9106.fb_height, 160);

    // Pre-programmed QVGA CASET/RASET (0..=239, 0..=319) + 240x320 LCDC refresh flips to 240x320.
    bus.write16(0x6000_0000, 0x002A);
    for b in [0u16, 0, 0, 239] {
        bus.write16(0x6002_0000, b);
    }
    bus.write16(0x6000_0000, 0x002B);
    for b in [0u16, 0, 1, 63] { // 319 = 0x013F
        bus.write16(0x6002_0000, b);
    }
    bus.write16(fb_src + ((319 * 240 + 239) * 2), 0xF800);
    bus.write32(0x20D0_0004, (320 << 16) | 240);
    bus.write32(0x20D0_002C, (320 << 16) | 240);
    bus.write32(0x20D0_0030, 240);
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.display.gc9106.fb_width, 240);
    assert_eq!(bus.display.gc9106.fb_height, 320);
    assert_eq!(bus.display.gc9106.framebuffer[319 * 240 + 239], 0xF800);

    // Subsequent partial 2x25 refresh stays in 240x320 QVGA mode.
    bus.write32(0x20D0_0004, (25 << 16) | 2);
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.display.gc9106.fb_width, 240);
    assert_eq!(bus.display.gc9106.fb_height, 320);
}

#[test]
fn decoupled_keymap_hot_swap_and_raw_vendor_keys() {
    use sc6531e_emu::config::KeymapProfile;
    use sc6531e_emu::periph::keypad::rc;

    let mut bus = Sc6531eBus::new();
    bus.set_chip(ChipVariant::Sc6531ba);
    // Sentinel word in PSRAM proves switching keymaps never resets VM memory.
    bus.write32(0x0400_1234, 0xCAFE_BABE);
    // Enable slot 0 press+release IRQs.
    bus.write32(0x8700_0004, (1 << 0) | (1 << 4));

    // Hot-swap to MIXX preset (independent of chip=Sc6531ba).
    bus.set_keymap(KeymapProfile::preset_mixx());
    let mixx_cases = [
        (key_code::CENTER, rc(0, 0)),
        (key_code::LEFT, rc(0, 1)),
        (key_code::RIGHT, rc(0, 2)),
        (key_code::DIGIT_7, rc(0, 3)),
        (key_code::UP, rc(1, 0)),
        (key_code::RSOFT, rc(1, 2)),
        (key_code::DIAL, rc(2, 0)),
        (key_code::LSOFT, rc(2, 1)),
        (key_code::DOWN, rc(2, 2)),
        (key_code::DIGIT_1, rc(3, 3)),
        (key_code::DIGIT_0, rc(1, 4)),
        (key_code::STAR, rc(1, 3)),
        (key_code::HASH, rc(1, 5)),
    ];
    for (canonical, expected_hw) in mixx_cases {
        bus.set_key(canonical, true);
        assert_eq!((bus.read32(0x8700_002C) & 0xFF) as u8, expected_hw);
        assert_ne!(bus.intc0.irq_raw & (1 << 12), 0);
        bus.write32(0x8700_0010, 1 << 0);
        bus.set_key(canonical, false);
        bus.write32(0x8700_0010, 1 << 4);
    }

    // Raw vendor key (0x70 at row 1, col 1 on MIXX).
    bus.set_raw_key(rc(1, 1), true);
    assert_eq!((bus.read32(0x8700_002C) & 0xFF) as u8, rc(1, 1));
    assert_ne!(bus.intc0.irq_raw & (1 << 12), 0);
    bus.write32(0x8700_0010, 1 << 0);
    bus.set_raw_key(rc(1, 1), false);
    bus.write32(0x8700_0010, 1 << 4);

    // Hot-swap to iPro preset without touching RAM.
    bus.set_keymap(KeymapProfile::preset_ipro());
    bus.set_key(key_code::RSOFT, true);
    assert_eq!((bus.read32(0x8700_002C) & 0xFF) as u8, rc(0, 4));
    bus.write32(0x8700_0010, 1 << 0);
    bus.set_key(key_code::RSOFT, false);
    bus.write32(0x8700_0010, 1 << 4);
    assert_eq!(bus.read32(0x0400_1234), 0xCAFE_BABE);

    // Clear override falls back cleanly to chip default (iPro for BA).
    bus.clear_keymap_override();
    bus.set_key(key_code::DIGIT_9, true);
    assert_eq!((bus.read32(0x8700_002C) & 0xFF) as u8, rc(4, 1));
    assert_eq!(bus.read32(0x0400_1234), 0xCAFE_BABE);
}

#[test]
fn batch1_picture_word_count_zero_and_caps() {
    use sc6531e_emu::periph::picture;

    let mut bus = Sc6531eBus::new();
    // C1: START with word_count == 0 must not pull the entire PSRAM bank.
    bus.write32(0x0400_0000, 0xAABB_CCDD);
    bus.write32(picture::BASE + picture::SCAN, 0x0400_0000);
    bus.write32(picture::BASE + picture::START, 1 << 31);
    assert_eq!(bus.picture.read32(picture::BASE + picture::STREAM_WORDS), 0);

    // C2: huge converter SIZE must not panic/OOM and still completes INT_CONVERTED.
    bus.write32(picture::BASE + picture::CTRL, 1 << 1);
    bus.write32(picture::BASE + picture::SIZE, (8190 << 16) | 4095);
    bus.write32(picture::BASE + picture::OUT_SIZE, (16 << 16) | 16);
    bus.write32(picture::BASE + picture::OUT_Y, 0x0401_0000);
    bus.write32(picture::BASE + picture::SCAN, 0x0402_0000);
    bus.write32(picture::BASE + picture::OUT_FMT, 4 << 4);
    bus.write32(picture::BASE + picture::CONVERT, 1);
    assert_ne!(
        bus.picture.read32(picture::BASE + picture::INT_STS) & picture::INT_CONVERTED,
        0
    );

    // C2: huge ZIPDEC dst_len fails cleanly with error bit 25 instead of aborting.
    bus.write32(0x20E0_000C, 0x0400_0000);
    bus.write32(0x20E0_0010, 0x0410_0000);
    bus.write32(0x20E0_0014, 32);
    bus.write32(0x20E0_0018, u32::MAX);
    bus.write32(0x20E0_0000, 1);
    assert_eq!(bus.read32(0x20E0_0008) & (1 << 25), 1 << 25);

    // C2: huge SDIO CMD18 transfer sets INT_ERR instead of allocating ~268 MiB.
    bus.sdio.load_image(vec![0u8; 4096]);
    bus.write32(0x2070_0000, 0x0400_1000);
    bus.write32(0x2070_0004, (65535 << 16) | 4095);
    bus.write32(0x2070_000C, 18 << 24);
    assert_ne!(bus.read32(0x2070_0030) & (1 << 15), 0);
}

#[test]
fn batch1_cp15_mixed_subpage_ap_not_cached_in_tlb() {
    use sc6531e_emu::bus::AccessType;
    use sc6531e_emu::cpu::cp15::Cp15;

    let mut bus = Sc6531eBus::new();
    let ttbr = 0x0430_0000u32;
    let l2_base = 0x0431_0000u32;
    // Coarse L1 entry for VA 0x0800_0000 (domain 0).
    bus.write32(ttbr + ((0x0800_0000 >> 20) << 2), l2_base | 0b01);
    // Small page (0b10): subpage 0 (0..0x3FF) = AP 0b11 (RW), subpage 1 (0x400..0x7FF) = AP 0b01 (no user access).
    let ap_bits = 0b01_01_01_11u32;
    bus.write32(l2_base, 0x0400_0000 | (ap_bits << 4) | 0b10);

    let mut cp15 = Cp15::new();
    cp15.domain_access = 0b01; // domain 0 = Client
    cp15.ttbr = ttbr;
    cp15.write(0, 1, 0, 0, cp15.control | 1);

    // User read on subpage 0 succeeds.
    assert_eq!(
        cp15.translate_va(&mut bus, 0x0800_0000, AccessType::Read, false),
        Ok(0x0400_0000)
    );
    // User read on subpage 1 MUST fault instead of inheriting subpage 0's cached AP.
    assert!(
        cp15.translate_va(&mut bus, 0x0800_0400, AccessType::Read, false)
            .is_err()
    );
}

#[test]
fn batch1_smc_write32_guard_and_sdio_sdhc_cmd6() {
    let mut bus = Sc6531eBus::new();
    // H4: write32 to PSRAM during SMC ID mode (bit 0 = 0) must not corrupt PSRAM.
    bus.write32(0x0400_2000, 0x1234_5678);
    bus.write32(0x2000_0084, 0); // enter ID mode
    assert!(bus.smc.in_id_mode());
    bus.write32(0x0400_2000, 0xDEAD_BEEF);
    bus.write32(0x2000_0084, 1); // exit ID mode
    assert_eq!(bus.read32(0x0400_2000), 0x1234_5678);

    // H7: SDHC always addresses by 512-byte sectors even when blk_size != 512.
    let mut img = vec![0u8; 4096];
    img[1024..1028].copy_from_slice(&0x55AA_33CCu32.to_le_bytes());
    img[128..132].copy_from_slice(&0x1111_2222u32.to_le_bytes());
    bus.sdio.load_image(img);
    bus.write32(0x2070_0000, 0x0400_3000); // SDMA_ADDR
    bus.write32(0x2070_0004, (1 << 16) | 64); // 1 block of 64 bytes
    bus.write32(0x2070_0008, 2); // sector 2 -> byte 1024 (not 2*64 = 128)
    bus.write32(0x2070_000C, 17 << 24);
    assert_eq!(bus.read32(0x0400_3000), 0x55AA_33CC);

    // H8: CMD6 with DATA_PRESENT writes 64 zero bytes to SDMA_ADDR.
    for i in 0..16u32 {
        bus.write32(0x0400_4000 + i * 4, 0xFFFF_FFFF);
    }
    bus.write32(0x2070_0000, 0x0400_4000);
    bus.write32(0x2070_000C, (6 << 24) | (1 << 21));
    assert_eq!(bus.read32(0x0400_4000), 0);
    assert_eq!(bus.read32(0x0400_403C), 0);
}

#[test]
fn batch1_adi_reversible_chip_switch_and_pbint_released() {
    let mut bus = Sc6531eBus::new();
    // E starts with PBINT (bit 1) pressed and LDO reg 0x4A8 = 0x23.
    assert_eq!(bus.read16(0x8200_14A8), 0x23);
    assert_ne!(bus.adi.eic_inputs() & (1 << 1), 0);

    // Switch to BA: E LDO cleared, BA RTC set, active-low PBINT (bit 3) asserted (0) on cold boot.
    bus.set_chip(ChipVariant::Sc6531ba);
    assert_eq!(bus.read16(0x8200_14A8), 0);
    assert_eq!(bus.read16(0x8200_1650), 0xBB00);
    assert_eq!(bus.adi.eic_inputs() & (1 << 3), 0, "BA PBINT asserted on cold boot");
    bus.adi.set_power_key(false);
    assert_ne!(bus.adi.eic_inputs() & (1 << 3), 0, "releasing BA PBINT sets bit 3 high");

    // Switch back to E: restores E LDO, clears BA RTC, restores E PBINT.
    bus.set_chip(ChipVariant::Sc6531e);
    assert_eq!(bus.read16(0x8200_14A8), 0x23);
    assert_eq!(bus.read16(0x8200_1650), 0);
    assert_ne!(bus.adi.eic_inputs() & (1 << 1), 0);
}

#[test]
fn batch1_display_orientation_enable_and_spi1_data_guard() {
    let mut bus = Sc6531eBus::new();
    // H13: full 160x128 landscape persists on effective_dims(0), and clears qvga on full 128x160.
    assert_eq!(bus.display.gc9106.effective_dims_for(160, 128), (160, 128));
    assert_eq!(bus.display.gc9106.effective_dims(0), (160, 128));
    assert_eq!(bus.display.gc9106.effective_dims_for(240, 320), (240, 320));
    assert_eq!(bus.display.gc9106.effective_dims_for(2, 25), (240, 320));
    assert_eq!(bus.display.gc9106.effective_dims_for(128, 160), (128, 160));

    // H14: LCDC_CTRL bit 3 without enable bit 0 must not fire refresh/IRQ.
    bus.write32(0x20D0_0110, 1);
    bus.write32(0x20D0_0000, 1 << 3);
    assert_eq!(bus.intc0.irq_raw & (1 << 22), 0);
    assert_eq!(bus.dbg_lcdc_copies, 0);

    // H14: partial ToPanel refresh preserves untouched pixels outside CASET/RASET.
    bus.display.gc9106.set_dims(128, 160);
    bus.display.gc9106.framebuffer[0] = 0x1234;
    bus.write16(0x6000_0000, 0x002A);
    for b in [0u16, 10, 0, 11] {
        bus.write16(0x6002_0000, b);
    }
    bus.write16(0x6000_0000, 0x002B);
    for b in [0u16, 20, 0, 21] {
        bus.write16(0x6002_0000, b);
    }
    let src = 0x0405_0000u32;
    for i in 0..4u32 {
        bus.write16(src + i * 2, 0xF800);
    }
    bus.write32(0x20D0_0004, (2 << 16) | 2);
    bus.write32(0x20D0_0020, 0x0000_4251);
    bus.write32(0x20D0_0024, src >> 2);
    bus.write32(0x20D0_002C, (2 << 16) | 2);
    bus.write32(0x20D0_0030, 2);
    bus.write32(0x20D0_0034, (20 << 16) | 10);
    bus.write32(0x20D0_00E0, 0x0000_0034);
    bus.write32(0x20D0_00E4, 0x6002_0000 >> 2);
    bus.write32(0x20D0_0000, (1 << 3) | 1);
    assert_eq!(bus.display.gc9106.framebuffer[0], 0x1234, "outside partial window kept");
    assert_eq!(bus.display.gc9106.framebuffer[20 * 128 + 10], 0xF800, "partial dst_x/dst_y copied");

    // H16: spi1_write32 in data mode must not hijack 0xDA..=0xDC high bytes as RDID reads.
    bus.display.spi1_write32(0x64, 1);
    bus.display.spi1_write32(0x54, 0x8000); // data mode
    bus.display.gc9106.write_cmd(0x2C);
    bus.display.spi1_write32(0x00, 0x0000_DA42);
    bus.display.spi1_write32(0x00, 0x0000_DB11);
    assert_eq!(bus.display.spi1_read32(0x00), 0, "data write must not load RDID read buffer");
}

#[test]
fn batch1_dsp_write_int_clr_no_double_tx_ack() {
    let mut bus = Sc6531eBus::new();
    let hci_cmd = [0x01u8, 0x03, 0x0C, 0x00];
    for (i, &b) in hci_cmd.iter().enumerate() {
        bus.write8(0x3010_0400 + i as u32, b);
    }
    bus.write32(0x3010_03FC, hci_cmd.len() as u32);
    // Writing bits 15 (CP_TX_ACK clear) and 13 (ARM_TX_DOORBELL) together must NOT re-assert bit 15.
    bus.write32(0x8B00_0160, (1 << 15) | (1 << 13));
    assert_eq!(bus.read32(0x8B00_0140) & (1 << 15), 0);
    assert_eq!(bus.read32(0x3010_03F8), 0);
}
