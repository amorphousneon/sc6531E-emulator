//! Pure-Rust MBR + FAT32 reader/writer for the SD Image Editor.
//!
//! Used natively on Windows (and anywhere `dosfstools`/`mtools` are not
//! installed), with zero external dependencies and streaming `File` I/O.

use super::sd_editor::{MBR_PARTITION_OFFSET, SdDir, build_mbr};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const SECTOR_BYTES: usize = 512;
const RESERVED_SECTORS: u32 = 32;
const NUM_FATS: u32 = 2;
const ROOT_CLUSTER: u32 = 2;
const EOC: u32 = 0x0FFF_FFFF;
const EOC_MIN: u32 = 0x0FFF_FFF8;

const ATTR_READ_ONLY: u8 = 0x01;
const ATTR_HIDDEN: u8 = 0x02;
const ATTR_SYSTEM: u8 = 0x04;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_VOLUME_ID;

const DEFAULT_DOS_TIME: u16 = 0x0000; // 00:00:00
const DEFAULT_DOS_DATE: u16 = ((2021 - 1980) << 9) | (1 << 5) | 1; // 2021-01-01

#[derive(Clone, Copy, Debug)]
struct Fat32Layout {
    part_offset: u64,
    total_sectors: u32,
    reserved_sectors: u32,
    num_fats: u32,
    fat_sectors: u32,
    spc: u32,
    root_cluster: u32,
    data_start_sector: u32,
    total_clusters: u32,
}

impl Fat32Layout {
    fn for_partition(part_offset: u64, part_bytes: u64) -> Result<Self, String> {
        let total_sectors = (part_bytes / SECTOR_BYTES as u64) as u32;
        if total_sectors <= RESERVED_SECTORS + NUM_FATS + 8 {
            return Err("Partition is too small for FAT32".to_string());
        }
        let mb = part_bytes / (1024 * 1024);
        let spc: u32 = if mb <= 256 {
            1
        } else if mb <= 512 {
            2
        } else if mb <= 1024 {
            4
        } else {
            8
        };

        let mut fat_sectors = 1u32;
        loop {
            let overhead = RESERVED_SECTORS + NUM_FATS * fat_sectors;
            if total_sectors <= overhead {
                return Err("Partition is too small for FAT32 metadata".to_string());
            }
            let data_sectors = total_sectors - overhead;
            let clusters = data_sectors / spc;
            let needed = ((clusters + 2) * 4).div_ceil(SECTOR_BYTES as u32);
            if needed == fat_sectors {
                let data_start_sector = RESERVED_SECTORS + NUM_FATS * fat_sectors;
                return Ok(Self {
                    part_offset,
                    total_sectors,
                    reserved_sectors: RESERVED_SECTORS,
                    num_fats: NUM_FATS,
                    fat_sectors,
                    spc,
                    root_cluster: ROOT_CLUSTER,
                    data_start_sector,
                    total_clusters: clusters,
                });
            }
            fat_sectors = needed;
        }
    }

    fn from_bpb(part_offset: u64, bpb: &[u8; SECTOR_BYTES]) -> Result<Self, String> {
        let bps = u16::from_le_bytes([bpb[11], bpb[12]]) as u32;
        if bps != SECTOR_BYTES as u32 {
            return Err(format!("Unsupported FAT32 sector size: {bps} bytes"));
        }
        let spc = bpb[13] as u32;
        let reserved_sectors = u16::from_le_bytes([bpb[14], bpb[15]]) as u32;
        let num_fats = bpb[16] as u32;
        let total_16 = u16::from_le_bytes([bpb[19], bpb[20]]) as u32;
        let fat_16 = u16::from_le_bytes([bpb[22], bpb[23]]) as u32;
        let total_32 = u32::from_le_bytes([bpb[32], bpb[33], bpb[34], bpb[35]]);
        let fat_32 = u32::from_le_bytes([bpb[36], bpb[37], bpb[38], bpb[39]]);
        let root_cluster = u32::from_le_bytes([bpb[44], bpb[45], bpb[46], bpb[47]]);
        if spc == 0 || !spc.is_power_of_two() || num_fats == 0 || root_cluster < 2 {
            return Err("Invalid FAT32 BPB geometry".to_string());
        }
        let total_sectors = if total_32 != 0 { total_32 } else { total_16 };
        let fat_sectors = if fat_32 != 0 { fat_32 } else { fat_16 };
        if fat_sectors == 0 || fat_16 != 0 {
            return Err("Image is not FAT32 (only FAT32 volumes are supported)".to_string());
        }
        let data_start_sector = reserved_sectors
            .checked_add(num_fats.saturating_mul(fat_sectors))
            .ok_or_else(|| "FAT32 metadata overflows".to_string())?;
        if total_sectors <= data_start_sector {
            return Err("Invalid FAT32 data region size".to_string());
        }
        let total_clusters = (total_sectors - data_start_sector) / spc;
        Ok(Self {
            part_offset,
            total_sectors,
            reserved_sectors,
            num_fats,
            fat_sectors,
            spc,
            root_cluster,
            data_start_sector,
            total_clusters,
        })
    }

    #[inline]
    fn cluster_bytes(&self) -> usize {
        self.spc as usize * SECTOR_BYTES
    }

    #[inline]
    fn cluster_offset(&self, cluster: u32) -> u64 {
        let sector = self.data_start_sector as u64 + (cluster as u64 - 2) * self.spc as u64;
        self.part_offset + sector * SECTOR_BYTES as u64
    }

    #[inline]
    fn fat_entry_offset(&self, fat_idx: u32, cluster: u32) -> u64 {
        let fat_start = self.reserved_sectors as u64 + fat_idx as u64 * self.fat_sectors as u64;
        self.part_offset + fat_start * SECTOR_BYTES as u64 + cluster as u64 * 4
    }

    fn build_boot_sector(&self) -> [u8; SECTOR_BYTES] {
        let mut bs = [0u8; SECTOR_BYTES];
        bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        bs[3..11].copy_from_slice(b"MSDOS5.0");
        bs[11..13].copy_from_slice(&(SECTOR_BYTES as u16).to_le_bytes());
        bs[13] = self.spc as u8;
        bs[14..16].copy_from_slice(&(self.reserved_sectors as u16).to_le_bytes());
        bs[16] = self.num_fats as u8;
        // Media descriptor: fixed disk
        bs[21] = 0xF8;
        bs[24..26].copy_from_slice(&63u16.to_le_bytes()); // sectors/track
        bs[26..28].copy_from_slice(&255u16.to_le_bytes()); // heads
        let hidden = (self.part_offset / SECTOR_BYTES as u64) as u32;
        bs[28..32].copy_from_slice(&hidden.to_le_bytes());
        bs[32..36].copy_from_slice(&self.total_sectors.to_le_bytes());
        bs[36..40].copy_from_slice(&self.fat_sectors.to_le_bytes());
        bs[44..48].copy_from_slice(&self.root_cluster.to_le_bytes());
        bs[48..50].copy_from_slice(&1u16.to_le_bytes()); // FSInfo sector
        bs[50..52].copy_from_slice(&6u16.to_le_bytes()); // Backup boot sector
        bs[64] = 0x80; // drive number
        bs[66] = 0x29; // extended boot sig
        bs[67..71].copy_from_slice(&volume_serial().to_le_bytes());
        bs[71..82].copy_from_slice(b"NO NAME    ");
        bs[82..90].copy_from_slice(b"FAT32   ");
        bs[510] = 0x55;
        bs[511] = 0xAA;
        bs
    }

    fn build_fsinfo(&self, free_count: u32, next_free: u32) -> [u8; SECTOR_BYTES] {
        let mut fs = [0u8; SECTOR_BYTES];
        fs[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
        fs[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
        fs[488..492].copy_from_slice(&free_count.to_le_bytes());
        fs[492..496].copy_from_slice(&next_free.to_le_bytes());
        fs[508..512].copy_from_slice(&0xAA55_0000u32.to_le_bytes());
        fs
    }
}

#[inline]
fn volume_serial() -> u32 {
    0x5C65_31E0
}

struct FatWriter {
    file: File,
    layout: Fat32Layout,
    next_cluster: u32,
}

impl FatWriter {
    fn write_fat_entry(&mut self, cluster: u32, val: u32) -> Result<(), String> {
        let bytes = val.to_le_bytes();
        for fat_idx in 0..self.layout.num_fats {
            let off = self.layout.fat_entry_offset(fat_idx, cluster);
            self.file
                .seek(SeekFrom::Start(off))
                .and_then(|_| self.file.write_all(&bytes))
                .map_err(|e| format!("FAT write failed: {e}"))?;
        }
        Ok(())
    }

    fn alloc_cluster(&mut self) -> Result<u32, String> {
        let c = self.next_cluster;
        if c >= self.layout.total_clusters + 2 {
            return Err("SD image is out of free FAT32 space".to_string());
        }
        self.next_cluster += 1;
        self.write_fat_entry(c, EOC)?;
        Ok(c)
    }

    fn zero_cluster(&mut self, cluster: u32) -> Result<(), String> {
        let zeros = vec![0u8; self.layout.cluster_bytes()];
        self.file
            .seek(SeekFrom::Start(self.layout.cluster_offset(cluster)))
            .and_then(|_| self.file.write_all(&zeros))
            .map_err(|e| format!("Cluster clear failed: {e}"))
    }

    fn write_chain_bytes(&mut self, first_cluster: u32, data: &[u8]) -> Result<(), String> {
        let cbytes = self.layout.cluster_bytes();
        let mut cur = first_cluster;
        let mut off = 0usize;
        loop {
            let end = (off + cbytes).min(data.len());
            self.file
                .seek(SeekFrom::Start(self.layout.cluster_offset(cur)))
                .and_then(|_| self.file.write_all(&data[off..end]))
                .map_err(|e| format!("Data write failed: {e}"))?;
            if end < off + cbytes {
                let pad = vec![0u8; off + cbytes - end];
                self.file
                    .write_all(&pad)
                    .map_err(|e| format!("Data pad failed: {e}"))?;
            }
            off = end;
            if off >= data.len() {
                break;
            }
            let next = self.alloc_cluster()?;
            self.write_fat_entry(cur, next)?;
            cur = next;
        }
        Ok(())
    }

    fn write_file_stream(
        &mut self,
        source: &Path,
        cancel: &AtomicBool,
    ) -> Result<(u32, u32), String> {
        let mut src = File::open(source)
            .map_err(|e| format!("Cannot read {}: {e}", source.display()))?;
        let file_len = src
            .metadata()
            .map_err(|e| format!("Cannot inspect {}: {e}", source.display()))?
            .len();
        if file_len == 0 {
            return Ok((0, 0));
        }
        if file_len > u32::MAX as u64 {
            return Err(format!("File too large for FAT32 (>4 GiB): {}", source.display()));
        }
        let cbytes = self.layout.cluster_bytes();
        let mut buf = vec![0u8; cbytes.max(64 * 1024).min(64 * 1024)];
        // Write cluster-by-cluster cleanly.
        if buf.len() != cbytes {
            buf.resize(cbytes, 0);
        }
        let first = self.alloc_cluster()?;
        let mut cur = first;
        let mut remaining = file_len;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Packaging cancelled.".to_string());
            }
            let to_read = (remaining as usize).min(cbytes);
            src.read_exact(&mut buf[..to_read])
                .map_err(|e| format!("Read failed on {}: {e}", source.display()))?;
            if to_read < cbytes {
                buf[to_read..cbytes].fill(0);
            }
            self.file
                .seek(SeekFrom::Start(self.layout.cluster_offset(cur)))
                .and_then(|_| self.file.write_all(&buf[..cbytes]))
                .map_err(|e| format!("Write failed on image: {e}"))?;
            remaining -= to_read as u64;
            if remaining == 0 {
                break;
            }
            let next = self.alloc_cluster()?;
            self.write_fat_entry(cur, next)?;
            cur = next;
        }
        Ok((first, file_len as u32))
    }

    fn write_dir(
        &mut self,
        dir: &SdDir,
        cluster: u32,
        parent_cluster: u32,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let mut entries: Vec<u8> = Vec::new();
        if cluster != self.layout.root_cluster {
            entries.extend_from_slice(&make_sfn_entry(*b".          ", ATTR_DIRECTORY, cluster, 0));
            let parent_val = if parent_cluster == self.layout.root_cluster {
                0
            } else {
                parent_cluster
            };
            entries.extend_from_slice(&make_sfn_entry(
                *b"..         ",
                ATTR_DIRECTORY,
                parent_val,
                0,
            ));
        }

        let mut used_sfn: HashSet<[u8; 11]> = HashSet::new();
        used_sfn.insert(*b".          ");
        used_sfn.insert(*b"..         ");

        for (name, sub) in &dir.dirs {
            if cancel.load(Ordering::Relaxed) {
                return Err("Packaging cancelled.".to_string());
            }
            let (sfn, needs_lfn) = generate_sfn(name, &mut used_sfn);
            let sub_cluster = self.alloc_cluster()?;
            self.zero_cluster(sub_cluster)?;
            self.write_dir(sub, sub_cluster, cluster, cancel)?;
            if needs_lfn {
                append_lfn_entries(&mut entries, name, &sfn);
            }
            entries.extend_from_slice(&make_sfn_entry(sfn, ATTR_DIRECTORY, sub_cluster, 0));
        }

        for (name, file) in &dir.files {
            if cancel.load(Ordering::Relaxed) {
                return Err("Packaging cancelled.".to_string());
            }
            let (sfn, needs_lfn) = generate_sfn(name, &mut used_sfn);
            let (first_cluster, size) = self.write_file_stream(&file.source, cancel)?;
            if needs_lfn {
                append_lfn_entries(&mut entries, name, &sfn);
            }
            entries.extend_from_slice(&make_sfn_entry(sfn, ATTR_ARCHIVE, first_cluster, size));
        }

        self.write_chain_bytes(cluster, &entries)
    }

    fn update_fsinfo(&mut self) -> Result<(), String> {
        let used = self.next_cluster.saturating_sub(2);
        let free = self.layout.total_clusters.saturating_sub(used);
        let fsinfo = self.layout.build_fsinfo(free, self.next_cluster);
        for sec in [1u64, 7u64] {
            self.file
                .seek(SeekFrom::Start(self.layout.part_offset + sec * SECTOR_BYTES as u64))
                .and_then(|_| self.file.write_all(&fsinfo))
                .map_err(|e| format!("FSInfo write failed: {e}"))?;
        }
        Ok(())
    }
}

/// Package `tree` into a brand-new MBR + FAT32 image at `dest` without any external tools.
pub fn package_fat32_native(
    tree: &SdDir,
    size_mb: u64,
    dest: &Path,
    cancel: &AtomicBool,
) -> Result<u64, String> {
    let total_bytes = size_mb.saturating_mul(1024 * 1024);
    let total_sectors = total_bytes / SECTOR_BYTES as u64;
    let part_bytes = total_bytes - MBR_PARTITION_OFFSET;
    let layout = Fat32Layout::for_partition(MBR_PARTITION_OFFSET, part_bytes)?;

    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(dest)
        .map_err(|e| format!("Cannot create image {}: {e}", dest.display()))?;
    file.set_len(total_bytes)
        .map_err(|e| format!("Cannot size image {}: {e}", dest.display()))?;

    let mbr = build_mbr(total_sectors);
    file.seek(SeekFrom::Start(0))
        .and_then(|_| file.write_all(&mbr))
        .map_err(|e| format!("Cannot write MBR: {e}"))?;

    let bs = layout.build_boot_sector();
    for sec in [0u64, 6u64] {
        file.seek(SeekFrom::Start(layout.part_offset + sec * SECTOR_BYTES as u64))
            .and_then(|_| file.write_all(&bs))
            .map_err(|e| format!("Cannot write FAT32 boot sector: {e}"))?;
    }

    let mut writer = FatWriter {
        file,
        layout,
        next_cluster: ROOT_CLUSTER + 1,
    };
    writer.write_fat_entry(0, 0x0FFF_FFF8)?;
    writer.write_fat_entry(1, 0x0FFF_FFFF)?;
    writer.write_fat_entry(ROOT_CLUSTER, EOC)?;
    writer.zero_cluster(ROOT_CLUSTER)?;
    writer.write_dir(tree, ROOT_CLUSTER, 0, cancel)?;
    writer.update_fsinfo()?;
    writer
        .file
        .flush()
        .map_err(|e| format!("Cannot flush image {}: {e}", dest.display()))?;
    Ok(total_bytes)
}

/// Extract an existing MBR-partitioned or superfloppy FAT32 image read-only into `extract_dir`.
pub fn extract_fat32_native(
    image: &Path,
    partition_offset: Option<u64>,
    extract_dir: &Path,
) -> Result<(), String> {
    let part_offset = partition_offset.unwrap_or(0);
    let mut file =
        File::open(image).map_err(|e| format!("Cannot open image {}: {e}", image.display()))?;
    let mut bpb = [0u8; SECTOR_BYTES];
    file.seek(SeekFrom::Start(part_offset))
        .and_then(|_| file.read_exact(&mut bpb))
        .map_err(|e| format!("Cannot read FAT32 boot sector: {e}"))?;
    let layout = Fat32Layout::from_bpb(part_offset, &bpb)?;
    std::fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Cannot create extraction folder: {e}"))?;
    extract_dir_chain(&mut file, &layout, layout.root_cluster, extract_dir, 0)
}

fn read_fat_entry(file: &mut File, layout: &Fat32Layout, cluster: u32) -> Result<u32, String> {
    let mut buf = [0u8; 4];
    file.seek(SeekFrom::Start(layout.fat_entry_offset(0, cluster)))
        .and_then(|_| file.read_exact(&mut buf))
        .map_err(|e| format!("Cannot read FAT entry {cluster}: {e}"))?;
    Ok(u32::from_le_bytes(buf) & 0x0FFF_FFFF)
}

fn read_cluster_chain(
    file: &mut File,
    layout: &Fat32Layout,
    start_cluster: u32,
) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let mut cur = start_cluster;
    let mut visited = HashSet::new();
    let cbytes = layout.cluster_bytes();
    while (2..layout.total_clusters + 2).contains(&cur) {
        if !visited.insert(cur) {
            return Err(format!("Cyclic FAT32 cluster chain at {cur}"));
        }
        let start = data.len();
        data.resize(start + cbytes, 0);
        file.seek(SeekFrom::Start(layout.cluster_offset(cur)))
            .and_then(|_| file.read_exact(&mut data[start..start + cbytes]))
            .map_err(|e| format!("Cannot read cluster {cur}: {e}"))?;
        let next = read_fat_entry(file, layout, cur)?;
        if next >= EOC_MIN || next < 2 {
            break;
        }
        cur = next;
    }
    Ok(data)
}

fn extract_dir_chain(
    file: &mut File,
    layout: &Fat32Layout,
    start_cluster: u32,
    out_dir: &Path,
    depth: usize,
) -> Result<(), String> {
    if depth > 64 {
        return Err("FAT32 directory nesting is too deep".to_string());
    }
    let dir_data = read_cluster_chain(file, layout, start_cluster)?;
    let mut lfn_parts: Vec<(u8, u8, Vec<u16>)> = Vec::new();

    for ent in dir_data.chunks_exact(32) {
        if ent[0] == 0x00 {
            break;
        }
        if ent[0] == 0xE5 {
            lfn_parts.clear();
            continue;
        }
        let attr = ent[11];
        if attr == ATTR_LFN {
            let seq = ent[0];
            let csum = ent[13];
            let mut chars = Vec::with_capacity(13);
            for off in [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30] {
                chars.push(u16::from_le_bytes([ent[off], ent[off + 1]]));
            }
            if (seq & 0x40) != 0 {
                lfn_parts.clear();
            }
            lfn_parts.push((seq & 0x1F, csum, chars));
            continue;
        }
        if (attr & ATTR_VOLUME_ID) != 0 {
            lfn_parts.clear();
            continue;
        }
        let mut sfn = [0u8; 11];
        sfn.copy_from_slice(&ent[0..11]);
        let expected_csum = sfn_checksum(&sfn);
        let name = if !lfn_parts.is_empty()
            && lfn_parts.iter().all(|&(_, c, _)| c == expected_csum)
        {
            lfn_parts.sort_by_key(|&(seq, _, _)| seq);
            let mut utf16 = Vec::new();
            for (_, _, part) in lfn_parts.drain(..) {
                for ch in part {
                    if ch == 0x0000 {
                        break;
                    }
                    if ch != 0xFFFF {
                        utf16.push(ch);
                    }
                }
            }
            String::from_utf16_lossy(&utf16)
        } else {
            lfn_parts.clear();
            decode_sfn(&sfn, ent[12])
        };
        if name == "." || name == ".." || name.is_empty() {
            continue;
        }
        if name.contains('/') || name.contains('\\') {
            return Err(format!("Unsafe FAT32 entry name '{name}'"));
        }
        let hi = u16::from_le_bytes([ent[20], ent[21]]) as u32;
        let lo = u16::from_le_bytes([ent[26], ent[27]]) as u32;
        let cluster = (hi << 16) | lo;
        let size = u32::from_le_bytes([ent[28], ent[29], ent[30], ent[31]]) as u64;
        let target = out_dir.join(&name);

        if (attr & ATTR_DIRECTORY) != 0 {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("Cannot create folder {}: {e}", target.display()))?;
            if cluster >= 2 {
                extract_dir_chain(file, layout, cluster, &target, depth + 1)?;
            }
        } else {
            extract_file_stream(file, layout, cluster, size, &target)?;
        }
    }
    Ok(())
}

fn extract_file_stream(
    file: &mut File,
    layout: &Fat32Layout,
    start_cluster: u32,
    size: u64,
    dest: &Path,
) -> Result<(), String> {
    let mut out = File::create(dest)
        .map_err(|e| format!("Cannot create extracted file {}: {e}", dest.display()))?;
    if size == 0 || start_cluster < 2 {
        return Ok(());
    }
    let cbytes = layout.cluster_bytes();
    let mut buf = vec![0u8; cbytes];
    let mut cur = start_cluster;
    let mut remaining = size;
    let mut visited = HashSet::new();
    while remaining > 0 && (2..layout.total_clusters + 2).contains(&cur) {
        if !visited.insert(cur) {
            return Err(format!("Cyclic FAT32 file chain at {cur}"));
        }
        let take = (remaining as usize).min(cbytes);
        file.seek(SeekFrom::Start(layout.cluster_offset(cur)))
            .and_then(|_| file.read_exact(&mut buf[..take]))
            .map_err(|e| format!("Cannot read cluster {cur}: {e}"))?;
        out.write_all(&buf[..take])
            .map_err(|e| format!("Cannot write {}: {e}", dest.display()))?;
        remaining -= take as u64;
        if remaining == 0 {
            break;
        }
        let next = read_fat_entry(file, layout, cur)?;
        if next >= EOC_MIN || next < 2 {
            break;
        }
        cur = next;
    }
    Ok(())
}

fn make_sfn_entry(sfn: [u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0..11].copy_from_slice(&sfn);
    e[11] = attr;
    e[14..16].copy_from_slice(&DEFAULT_DOS_TIME.to_le_bytes());
    e[16..18].copy_from_slice(&DEFAULT_DOS_DATE.to_le_bytes());
    e[18..20].copy_from_slice(&DEFAULT_DOS_DATE.to_le_bytes());
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[22..24].copy_from_slice(&DEFAULT_DOS_TIME.to_le_bytes());
    e[24..26].copy_from_slice(&DEFAULT_DOS_DATE.to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    e
}

fn sfn_checksum(sfn: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for &b in sfn {
        sum = sum.rotate_right(1).wrapping_add(b);
    }
    sum
}

fn is_valid_sfn_char(b: u8) -> bool {
    matches!(
        b,
        b'A'..=b'Z'
            | b'0'..=b'9'
            | b'!'
            | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'-'
            | b'@'
            | b'^'
            | b'_'
            | b'`'
            | b'{'
            | b'}'
            | b'~'
    )
}

fn generate_sfn(name: &str, used: &mut HashSet<[u8; 11]>) -> ([u8; 11], bool) {
    let (base_raw, ext_raw) = match name.rfind('.') {
        Some(dot) if dot > 0 => (&name[..dot], &name[dot + 1..]),
        _ => (name, ""),
    };

    // Fast path: exact 8.3 uppercase ASCII name needs no LFN.
    let exact_base = !base_raw.is_empty()
        && base_raw.len() <= 8
        && base_raw.bytes().all(is_valid_sfn_char);
    let exact_ext = ext_raw.len() <= 3 && ext_raw.bytes().all(is_valid_sfn_char);
    if exact_base && exact_ext && !name.starts_with('.') {
        let mut sfn = [b' '; 11];
        sfn[..base_raw.len()].copy_from_slice(base_raw.as_bytes());
        sfn[8..8 + ext_raw.len()].copy_from_slice(ext_raw.as_bytes());
        if used.insert(sfn) {
            return (sfn, false);
        }
    }

    let clean_base: Vec<u8> = base_raw
        .bytes()
        .map(|b| b.to_ascii_uppercase())
        .filter(|&b| is_valid_sfn_char(b))
        .collect();
    let clean_ext: Vec<u8> = ext_raw
        .bytes()
        .map(|b| b.to_ascii_uppercase())
        .filter(|&b| is_valid_sfn_char(b))
        .take(3)
        .collect();

    for n in 1u32..999_999 {
        let suffix = format!("~{n}");
        let max_prefix = 8usize.saturating_sub(suffix.len());
        let mut sfn = [b' '; 11];
        let take = clean_base.len().min(max_prefix);
        if take == 0 {
            sfn[0] = b'X';
            sfn[1..1 + suffix.len()].copy_from_slice(suffix.as_bytes());
        } else {
            sfn[..take].copy_from_slice(&clean_base[..take]);
            sfn[take..take + suffix.len()].copy_from_slice(suffix.as_bytes());
        }
        sfn[8..8 + clean_ext.len()].copy_from_slice(&clean_ext);
        if used.insert(sfn) {
            return (sfn, true);
        }
    }
    let fallback = *b"FILE~999   ";
    used.insert(fallback);
    (fallback, true)
}

fn append_lfn_entries(out: &mut Vec<u8>, name: &str, sfn: &[u8; 11]) {
    let csum = sfn_checksum(sfn);
    let mut utf16: Vec<u16> = name.encode_utf16().collect();
    let count = utf16.len().div_ceil(13);
    if utf16.len() < count * 13 {
        utf16.push(0x0000);
        utf16.resize(count * 13, 0xFFFF);
    }
    for seq in (1..=count).rev() {
        let chunk = &utf16[(seq - 1) * 13..seq * 13];
        let mut e = [0u8; 32];
        e[0] = seq as u8 | if seq == count { 0x40 } else { 0 };
        e[11] = ATTR_LFN;
        e[13] = csum;
        for (i, &off) in [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]
            .iter()
            .enumerate()
        {
            e[off..off + 2].copy_from_slice(&chunk[i].to_le_bytes());
        }
        out.extend_from_slice(&e);
    }
}

fn decode_sfn(sfn: &[u8; 11], nt_res: u8) -> String {
    let base_raw = std::str::from_utf8(&sfn[0..8]).unwrap_or("").trim_end();
    let ext_raw = std::str::from_utf8(&sfn[8..11]).unwrap_or("").trim_end();
    let base = if (nt_res & 0x08) != 0 {
        base_raw.to_ascii_lowercase()
    } else {
        base_raw.to_string()
    };
    let ext = if (nt_res & 0x10) != 0 {
        ext_raw.to_ascii_lowercase()
    } else {
        ext_raw.to_string()
    };
    if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sd_editor::EntryOrigin;

    #[test]
    fn native_fat32_roundtrip_with_lfn_and_subdirs() {
        let dir = std::env::temp_dir().join(format!(
            "sc6531e_native_fat32_{}_{}",
            std::process::id(),
            super::super::sd_editor::MBR_PARTITION_OFFSET
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let src_dir = dir.join("src");
        let ext_dir = dir.join("ext");
        let img = dir.join("test.img");
        std::fs::create_dir_all(&src_dir).unwrap();

        let f1 = src_dir.join("hello.txt");
        let f2 = src_dir.join("Very Long Track Name - Artist (Remix).mp3");
        let payload1 = b"Hello pure-Rust FAT32!";
        let payload2: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&f1, payload1).unwrap();
        std::fs::write(&f2, &payload2).unwrap();

        let mut tree = SdDir::new(EntryOrigin::Staged);
        tree.mkdir(&[], "Music").unwrap();
        tree.add_external_path(&[], &f1).unwrap();
        tree.add_external_path(&["Music".to_string()], &f2).unwrap();

        let cancel = AtomicBool::new(false);
        let bytes = package_fat32_native(&tree, 32, &img, &cancel).expect("package");
        assert_eq!(bytes, 32 * 1024 * 1024);

        extract_fat32_native(&img, Some(MBR_PARTITION_OFFSET), &ext_dir).expect("extract");
        assert_eq!(std::fs::read(ext_dir.join("hello.txt")).unwrap(), payload1);
        assert_eq!(
            std::fs::read(
                ext_dir
                    .join("Music")
                    .join("Very Long Track Name - Artist (Remix).mp3")
            )
            .unwrap(),
            payload2
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
