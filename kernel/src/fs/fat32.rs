use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use spin::Mutex;

use crate::drivers::ahci::{self, SECTOR_SIZE};
use crate::drivers::nvme;

#[inline]
fn block_sectors_total() -> Option<u64> {
    if let Some(d) = ahci::info() {
        return Some(d.sectors);
    }
    nvme::info()
        .filter(|n| n.block_size == SECTOR_SIZE)
        .map(|n| n.blocks)
}

#[inline]
fn block_read(lba: u64, count: u16, dst: &mut [u8]) -> Result<(), &'static str> {
    if ahci::info().is_some() {
        ahci::read_sectors(lba, count, dst)
    } else {
        nvme::read_blocks(lba, count, dst)
    }
}

#[inline]
fn block_write(lba: u64, count: u16, src: &[u8]) -> Result<(), &'static str> {
    if ahci::info().is_some() {
        ahci::write_sectors(lba, count, src)
    } else {
        nvme::write_blocks(lba, count, src)
    }
}

const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_DIRECTORY: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;
const EOC_MIN: u32 = 0x0FFF_FFF8;
const FAT_MASK: u32 = 0x0FFF_FFFF;

#[derive(Clone)]
pub struct Fat32Info {
    pub label: String,
    pub part_lba: u64,
    pub cluster_bytes: usize,
    pub total_clusters: u32,
    pub free_clusters: u32,
}

struct Fat32Volume {
    part_lba: u64,
    sectors_per_cluster: u32,
    reserved_sectors: u32,
    num_fats: u32,
    fat_size_sectors: u32,
    root_cluster: u32,
    data_start_lba: u64,
    total_clusters: u32,
    label: String,
}

static FAT32: Mutex<Option<Fat32Volume>> = Mutex::new(None);

#[inline]
fn le16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn le32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn valid_short_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'_' | b'-' | b'$' | b'~' | b'!' | b'#' | b'%' | b'&' | b'(' | b')' | b'@' | b'^'
        )
}

fn to_short_name(input: &str) -> Result<[u8; 11], &'static str> {
    let clean = input
        .trim()
        .trim_start_matches('/')
        .strip_prefix("disk/")
        .unwrap_or(input.trim().trim_start_matches('/'))
        .trim_start_matches('/');
    if clean.is_empty() || clean.contains('/') || clean.contains('\\') {
        return Err("Invalid filename (flat 8.3 names only in /disk root)");
    }
    let (base, ext) = match clean.rsplit_once('.') {
        Some((b, e)) => (b, e),
        None => (clean, ""),
    };
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return Err("Filename must fit 8.3 format");
    }
    let mut out = [b' '; 11];
    for (i, b) in base.bytes().enumerate() {
        let b = b.to_ascii_uppercase();
        if !valid_short_char(b) {
            return Err("Filename contains invalid FAT32 character");
        }
        out[i] = b;
    }
    for (i, b) in ext.bytes().enumerate() {
        let b = b.to_ascii_uppercase();
        if !valid_short_char(b) {
            return Err("Extension contains invalid FAT32 character");
        }
        out[8 + i] = b;
    }
    Ok(out)
}

fn format_short_name(raw: &[u8]) -> String {
    let base = core::str::from_utf8(&raw[0..8]).unwrap_or("").trim_end();
    let ext = core::str::from_utf8(&raw[8..11]).unwrap_or("").trim_end();
    if ext.is_empty() {
        String::from(base)
    } else {
        alloc::format!("{}.{}", base, ext)
    }
}

impl Fat32Volume {
    fn cluster_bytes(&self) -> usize {
        (self.sectors_per_cluster as usize) * SECTOR_SIZE
    }

    fn cluster_to_lba(&self, cluster: u32) -> u64 {
        self.data_start_lba + ((cluster - 2) as u64) * (self.sectors_per_cluster as u64)
    }

    fn max_cluster(&self) -> u32 {
        2 + self.total_clusters.saturating_sub(1)
    }

    fn read_fat_entry(&self, cluster: u32) -> Result<u32, &'static str> {
        let byte_off = (cluster as u64) * 4;
        let fat_sector = byte_off / SECTOR_SIZE as u64;
        let entry_off = (byte_off % SECTOR_SIZE as u64) as usize;
        let lba = self.part_lba + self.reserved_sectors as u64 + fat_sector;
        let mut sec = [0u8; SECTOR_SIZE];
        block_read(lba, 1, &mut sec)?;
        Ok(le32(&sec, entry_off) & FAT_MASK)
    }

    fn write_fat_entry(&self, cluster: u32, value: u32) -> Result<(), &'static str> {
        let byte_off = (cluster as u64) * 4;
        let fat_sector = byte_off / SECTOR_SIZE as u64;
        let entry_off = (byte_off % SECTOR_SIZE as u64) as usize;
        for fat in 0..self.num_fats {
            let lba = self.part_lba
                + self.reserved_sectors as u64
                + fat as u64 * self.fat_size_sectors as u64
                + fat_sector;
            let mut sec = [0u8; SECTOR_SIZE];
            block_read(lba, 1, &mut sec)?;
            let old = le32(&sec, entry_off);
            let updated = (old & 0xF000_0000) | (value & FAT_MASK);
            sec[entry_off..entry_off + 4].copy_from_slice(&updated.to_le_bytes());
            block_write(lba, 1, &sec)?;
        }
        Ok(())
    }

    fn read_cluster(&self, cluster: u32, dst: &mut [u8]) -> Result<(), &'static str> {
        if cluster < 2 || cluster > self.max_cluster() {
            return Err("FAT32 cluster out of range");
        }
        block_read(
            self.cluster_to_lba(cluster),
            self.sectors_per_cluster as u16,
            dst,
        )
    }

    fn write_cluster(&self, cluster: u32, src: &[u8]) -> Result<(), &'static str> {
        if cluster < 2 || cluster > self.max_cluster() {
            return Err("FAT32 cluster out of range");
        }
        block_write(
            self.cluster_to_lba(cluster),
            self.sectors_per_cluster as u16,
            src,
        )
    }

    fn alloc_cluster(&self) -> Result<u32, &'static str> {
        let max_cluster = self.max_cluster();
        for fat_sector in 0..self.fat_size_sectors {
            let lba = self.part_lba + self.reserved_sectors as u64 + fat_sector as u64;
            let mut sec = [0u8; SECTOR_SIZE];
            block_read(lba, 1, &mut sec)?;
            for idx in 0..SECTOR_SIZE / 4 {
                let cluster = fat_sector * 128 + idx as u32;
                if cluster < 2 {
                    continue;
                }
                if cluster > max_cluster {
                    return Err("FAT32 volume full");
                }
                if le32(&sec, idx * 4) & FAT_MASK == 0 {
                    self.write_fat_entry(cluster, 0x0FFF_FFFF)?;
                    return Ok(cluster);
                }
            }
        }
        Err("FAT32 volume full")
    }

    fn free_chain(&self, start: u32) -> Result<(), &'static str> {
        let mut cur = start;
        for _ in 0..65_536 {
            if cur < 2 || cur > self.max_cluster() {
                break;
            }
            let next = self.read_fat_entry(cur)?;
            self.write_fat_entry(cur, 0)?;
            if next < 2 || next >= EOC_MIN {
                break;
            }
            cur = next;
        }
        Ok(())
    }

    fn count_free_clusters(&self) -> u32 {
        let mut free = 0u32;
        let max_cluster = self.max_cluster();
        for fat_sector in 0..self.fat_size_sectors {
            let lba = self.part_lba + self.reserved_sectors as u64 + fat_sector as u64;
            let mut sec = [0u8; SECTOR_SIZE];
            if block_read(lba, 1, &mut sec).is_err() {
                break;
            }
            for idx in 0..SECTOR_SIZE / 4 {
                let cluster = fat_sector * 128 + idx as u32;
                if cluster >= 2 && cluster <= max_cluster && le32(&sec, idx * 4) & FAT_MASK == 0 {
                    free += 1;
                }
            }
        }
        free
    }

    fn root_clusters(&self) -> Result<Vec<u32>, &'static str> {
        let mut chain = Vec::new();
        let mut cur = self.root_cluster;
        for _ in 0..256 {
            if cur < 2 || cur > self.max_cluster() {
                break;
            }
            chain.push(cur);
            let next = self.read_fat_entry(cur)?;
            if next < 2 || next >= EOC_MIN {
                break;
            }
            cur = next;
        }
        Ok(chain)
    }

    fn list_root(&self) -> Result<Vec<(String, usize)>, &'static str> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; self.cluster_bytes()];
        for cluster in self.root_clusters()? {
            self.read_cluster(cluster, &mut buf)?;
            for chunk in buf.chunks_exact(32) {
                if chunk[0] == 0x00 {
                    return Ok(out);
                }
                if chunk[0] == 0xE5 {
                    continue;
                }
                let attr = chunk[11];
                if attr == ATTR_LFN || (attr & (ATTR_VOLUME_ID | ATTR_DIRECTORY)) != 0 {
                    continue;
                }
                out.push((format_short_name(&chunk[0..11]), le32(chunk, 28) as usize));
            }
        }
        Ok(out)
    }

    fn find_root_entry(
        &self,
        target: &[u8; 11],
    ) -> Result<Option<(u32, usize, u32, usize)>, &'static str> {
        let mut buf = vec![0u8; self.cluster_bytes()];
        for cluster in self.root_clusters()? {
            self.read_cluster(cluster, &mut buf)?;
            for (idx, chunk) in buf.chunks_exact(32).enumerate() {
                if chunk[0] == 0x00 {
                    return Ok(None);
                }
                if chunk[0] == 0xE5 {
                    continue;
                }
                let attr = chunk[11];
                if attr == ATTR_LFN || (attr & (ATTR_VOLUME_ID | ATTR_DIRECTORY)) != 0 {
                    continue;
                }
                if &chunk[0..11] == target {
                    let first = ((le16(chunk, 20) as u32) << 16) | le16(chunk, 26) as u32;
                    return Ok(Some((cluster, idx * 32, first, le32(chunk, 28) as usize)));
                }
            }
        }
        Ok(None)
    }

    fn read_file(&self, name: &str) -> Result<Option<Vec<u8>>, &'static str> {
        let short = match to_short_name(name) {
            Ok(s) => s,
            Err(_) => return Ok(None),
        };
        let Some((_, _, first, size)) = self.find_root_entry(&short)? else {
            return Ok(None);
        };
        if size == 0 || first < 2 {
            return Ok(Some(Vec::new()));
        }
        let cbytes = self.cluster_bytes();
        let mut out = Vec::with_capacity(size);
        let mut buf = vec![0u8; cbytes];
        let mut cur = first;
        let mut remaining = size;
        while remaining > 0 {
            self.read_cluster(cur, &mut buf)?;
            let take = remaining.min(cbytes);
            out.extend_from_slice(&buf[..take]);
            remaining -= take;
            if remaining == 0 {
                break;
            }
            cur = self.read_fat_entry(cur)?;
            if cur < 2 || cur >= EOC_MIN {
                break;
            }
        }
        Ok(Some(out))
    }

    fn write_file(&self, name: &str, data: &[u8]) -> Result<usize, &'static str> {
        let short = to_short_name(name)?;
        let cbytes = self.cluster_bytes();
        let old = self.find_root_entry(&short)?;
        let first = if data.is_empty() {
            0
        } else {
            let needed = (data.len() + cbytes - 1) / cbytes;
            let mut allocated = Vec::with_capacity(needed);
            for i in 0..needed {
                let cluster = self.alloc_cluster().map_err(|e| {
                    if !allocated.is_empty() {
                        let _ = self.free_chain(allocated[0]);
                    }
                    e
                })?;
                if i > 0 {
                    self.write_fat_entry(allocated[i - 1], cluster)?;
                }
                allocated.push(cluster);
            }
            let mut buf = vec![0u8; cbytes];
            for (i, &cluster) in allocated.iter().enumerate() {
                let start = i * cbytes;
                let end = (start + cbytes).min(data.len());
                buf.fill(0);
                buf[..end - start].copy_from_slice(&data[start..end]);
                if let Err(e) = self.write_cluster(cluster, &buf) {
                    let _ = self.free_chain(allocated[0]);
                    return Err(e);
                }
            }
            allocated[0]
        };

        let mut entry = [0u8; 32];
        entry[0..11].copy_from_slice(&short);
        entry[11] = ATTR_ARCHIVE;
        entry[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        entry[26..28].copy_from_slice(&((first & 0xFFFF) as u16).to_le_bytes());
        entry[28..32].copy_from_slice(&(data.len() as u32).to_le_bytes());

        if let Some((cluster, off, old_first, _)) = old {
            let mut buf = vec![0u8; cbytes];
            self.read_cluster(cluster, &mut buf)?;
            buf[off..off + 32].copy_from_slice(&entry);
            self.write_cluster(cluster, &buf)?;
            if old_first >= 2 {
                let _ = self.free_chain(old_first);
            }
            return Ok(data.len());
        }

        let mut buf = vec![0u8; cbytes];
        for cluster in self.root_clusters()? {
            self.read_cluster(cluster, &mut buf)?;
            for (idx, chunk) in buf.chunks_exact(32).enumerate() {
                if chunk[0] == 0x00 || chunk[0] == 0xE5 {
                    let off = idx * 32;
                    buf[off..off + 32].copy_from_slice(&entry);
                    self.write_cluster(cluster, &buf)?;
                    return Ok(data.len());
                }
            }
        }
        Err("FAT32 root directory full")
    }

    fn delete_file(&self, name: &str) -> Result<(), &'static str> {
        let short = to_short_name(name)?;
        let Some((cluster, off, first, _)) = self.find_root_entry(&short)? else {
            return Err("File not found in /disk");
        };
        let mut buf = vec![0u8; self.cluster_bytes()];
        self.read_cluster(cluster, &mut buf)?;
        buf[off] = 0xE5;
        self.write_cluster(cluster, &buf)?;
        if first >= 2 {
            self.free_chain(first)?;
        }
        Ok(())
    }

    fn info(&self) -> Fat32Info {
        Fat32Info {
            label: self.label.clone(),
            part_lba: self.part_lba,
            cluster_bytes: self.cluster_bytes(),
            total_clusters: self.total_clusters,
            free_clusters: self.count_free_clusters(),
        }
    }
}

fn parse_bpb(sec: &[u8; SECTOR_SIZE], part_lba: u64) -> Option<Fat32Volume> {
    if sec[510] != 0x55 || sec[511] != 0xAA {
        return None;
    }
    let bps = le16(sec, 11);
    let spc = sec[13] as u32;
    let reserved = le16(sec, 14) as u32;
    let fats = sec[16] as u32;
    let fat16 = le16(sec, 22);
    let total = le32(sec, 32);
    let fat32_size = le32(sec, 36);
    let root = le32(sec, 44);
    if bps != 512
        || spc == 0
        || !spc.is_power_of_two()
        || spc > 64
        || reserved == 0
        || fats == 0
        || fats > 2
        || fat16 != 0
        || fat32_size == 0
        || root < 2
    {
        return None;
    }
    if &sec[82..90] != b"FAT32   " && sec[66] != 0x29 {
        return None;
    }
    let data_offset = reserved as u64 + fats as u64 * fat32_size as u64;
    if total as u64 <= data_offset + spc as u64 {
        return None;
    }
    let total_clusters = ((total as u64 - data_offset) / spc as u64) as u32;
    if total_clusters < 16 {
        return None;
    }
    let raw_label = core::str::from_utf8(&sec[71..82])
        .unwrap_or("NO NAME")
        .trim();
    let label = if raw_label.is_empty() {
        String::from("NO NAME")
    } else {
        String::from(raw_label)
    };
    Some(Fat32Volume {
        part_lba,
        sectors_per_cluster: spc,
        reserved_sectors: reserved,
        num_fats: fats,
        fat_size_sectors: fat32_size,
        root_cluster: root,
        data_start_lba: part_lba + data_offset,
        total_clusters,
        label,
    })
}

fn detect() -> Option<Fat32Volume> {
    let mut sec = [0u8; SECTOR_SIZE];
    block_read(0, 1, &mut sec).ok()?;
    if let Some(vol) = parse_bpb(&sec, 0) {
        return Some(vol);
    }
    if sec[510] == 0x55 && sec[511] == 0xAA {
        for i in 0..4 {
            let off = 446 + i * 16;
            let ptype = sec[off + 4];
            let lba = le32(&sec, off + 8) as u64;
            if (ptype == 0x0B || ptype == 0x0C) && lba > 0 {
                let mut vbr = [0u8; SECTOR_SIZE];
                if block_read(lba, 1, &mut vbr).is_ok() {
                    if let Some(vol) = parse_bpb(&vbr, lba) {
                        return Some(vol);
                    }
                }
            }
        }
    }
    None
}

pub fn format() -> Result<Fat32Info, &'static str> {
    let total_drive_sectors = block_sectors_total().ok_or("No 512B AHCI/NVMe disk attached")?;
    if total_drive_sectors < 2048 {
        return Err("Storage disk too small for FAT32");
    }
    let total_sectors = total_drive_sectors.min(u32::MAX as u64) as u32;
    let spc = 8u32;
    let reserved = 32u32;
    let fats = 2u32;
    let cluster_count = total_sectors / spc;
    let fat_size = ((cluster_count + 2) * 4 + SECTOR_SIZE as u32 - 1) / SECTOR_SIZE as u32;

    let mut bpb = [0u8; SECTOR_SIZE];
    bpb[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bpb[3..11].copy_from_slice(b"SKYHAWK ");
    bpb[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes()); // 2 bytes (u16)
    bpb[13] = spc as u8;
    bpb[14..16].copy_from_slice(&(reserved as u16).to_le_bytes()); // 2 bytes (u16)
    bpb[16] = fats as u8;
    bpb[21] = 0xF8; // Fixed disk
    bpb[24..26].copy_from_slice(&63u16.to_le_bytes()); // 2 bytes (u16)
    bpb[26..28].copy_from_slice(&255u16.to_le_bytes()); // 2 bytes (u16)
    bpb[32..36].copy_from_slice(&total_sectors.to_le_bytes()); // 4 bytes (u32)
    bpb[36..40].copy_from_slice(&fat_size.to_le_bytes()); // 4 bytes (u32)
    bpb[44..48].copy_from_slice(&2u32.to_le_bytes()); // 4 bytes (u32)
    bpb[48..50].copy_from_slice(&1u16.to_le_bytes()); // 2 bytes (u16)
    bpb[50..52].copy_from_slice(&6u16.to_le_bytes()); // 2 bytes (u16)
    bpb[64] = 0x80;
    bpb[66] = 0x29;
    bpb[67..71].copy_from_slice(&0x534B_4857u32.to_le_bytes()); // 4 bytes (u32)
    bpb[71..82].copy_from_slice(b"SKYHAWKOS  ");
    bpb[82..90].copy_from_slice(b"FAT32   ");
    bpb[510] = 0x55;
    bpb[511] = 0xAA;

    let zeros = [0u8; SECTOR_SIZE];
    for sector in 0..reserved as u64 {
        block_write(sector, 1, &zeros)?;
    }
    block_write(0, 1, &bpb)?;
    block_write(6, 1, &bpb)?;

    let mut offset = 0u64;
    let fat_total = fats as u64 * fat_size as u64;
    while offset < fat_total {
        block_write(reserved as u64 + offset, 1, &zeros)?;
        offset += 1;
    }

    let mut fat = [0u8; SECTOR_SIZE];
    fat[0..4].copy_from_slice(&0x0FFF_FFF8u32.to_le_bytes());
    fat[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    fat[8..12].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
    for f in 0..fats {
        let start = reserved as u64 + f as u64 * fat_size as u64;
        block_write(start, 1, &fat)?;
    }

    let data_start = reserved as u64 + fats as u64 * fat_size as u64;
    let mut root = vec![0u8; spc as usize * SECTOR_SIZE];
    root[0..11].copy_from_slice(b"SKYHAWKOS  ");
    root[11] = ATTR_VOLUME_ID;
    block_write(data_start, spc as u16, &root)?;

    let vol = parse_bpb(&bpb, 0).ok_or("Formatted FAT32 BPB verification failed")?;
    let _ = vol.write_file(
        "WELCOME.TXT",
        b"skyhawkOS Persistent FAT32 Storage (/disk)\nTry: write NOTES.TXT Hello skyhawkOS!\n",
    );
    let info = vol.info();
    *FAT32.lock() = Some(vol);
    Ok(info)
}

pub fn init() -> Option<Fat32Info> {
    if block_sectors_total().is_none() {
        return None;
    }
    if let Some(vol) = detect() {
        let info = vol.info();
        crate::serial_println!(
            "[FAT32] Mounted /disk '{}' (LBA={}, {}B clusters, {}/{} free clusters)",
            info.label,
            info.part_lba,
            info.cluster_bytes,
            info.free_clusters,
            info.total_clusters
        );
        if let Ok(files) = vol.list_root() {
            for (name, len) in files {
                crate::serial_println!("[FAT32]   /disk/{} ({} bytes)", name, len);
            }
        }
        *FAT32.lock() = Some(vol);
        return Some(info);
    }
    crate::serial_println!("[FAT32] Unformatted SATA disk detected -- auto-formatting FAT32");
    match format() {
        Ok(info) => {
            crate::serial_println!(
                "[FAT32] Formatted & mounted /disk '{}' ({}B clusters)",
                info.label,
                info.cluster_bytes
            );
            Some(info)
        }
        Err(e) => {
            crate::serial_println!("[FAT32] Auto-format failed: {}", e);
            None
        }
    }
}

pub fn info() -> Option<Fat32Info> {
    FAT32.lock().as_ref().map(Fat32Volume::info)
}

pub fn list() -> Vec<(String, usize)> {
    FAT32
        .lock()
        .as_ref()
        .and_then(|v| v.list_root().ok())
        .unwrap_or_default()
}

pub fn read(name: &str) -> Option<Vec<u8>> {
    FAT32
        .lock()
        .as_ref()
        .and_then(|v| v.read_file(name).ok().flatten())
}

pub fn write(name: &str, data: &[u8]) -> Result<usize, &'static str> {
    let guard = FAT32.lock();
    guard
        .as_ref()
        .ok_or("No FAT32 volume mounted at /disk")?
        .write_file(name, data)
}

pub fn delete(name: &str) -> Result<(), &'static str> {
    let guard = FAT32.lock();
    guard
        .as_ref()
        .ok_or("No FAT32 volume mounted at /disk")?
        .delete_file(name)
}
