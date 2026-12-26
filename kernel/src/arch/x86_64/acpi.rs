use alloc::string::String;
use alloc::vec::Vec;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

use super::memory::{map_page, phys_to_virt, virt_to_phys, PageFlags, PAGE_SIZE};

/// Dedicated supervisor-only read-only higher-half window for unmapped firmware ACPI tables.
const ACPI_MAP_BASE: u64 = 0xFFFF_9820_0000_0000;
const ACPI_MAP_LIMIT: u64 = ACPI_MAP_BASE + 4 * 1024 * 1024;
static ACPI_NEXT_VA: AtomicU64 = AtomicU64::new(ACPI_MAP_BASE);

#[derive(Clone)]
pub struct AcpiTableEntry {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
    pub oem_id: String,
    pub phys_addr: u64,
    pub checksum_ok: bool,
}

impl AcpiTableEntry {
    pub fn sig_str(&self) -> &str {
        core::str::from_utf8(&self.signature).unwrap_or("????")
    }
}

#[derive(Clone, Copy, Default)]
pub struct MadtInfo {
    pub present: bool,
    pub lapic_phys: u64,
    pub has_legacy_pic: bool,
    pub cpu_count: usize,
    pub ioapic_count: usize,
    pub ioapic_phys: u32,
    pub iso_count: usize,
}

#[derive(Clone, Copy, Default)]
pub struct FadtInfo {
    pub present: bool,
    pub pm_profile: u8,
    pub sci_irq: u16,
    pub pm1a_cnt_blk: u32,
    pub pm_tmr_blk: u32,
    pub iapc_boot_arch: u16,
    pub has_boot_arch: bool,
}

impl FadtInfo {
    pub const fn profile_name(&self) -> &'static str {
        match self.pm_profile {
            1 => "Desktop",
            2 => "Mobile/Laptop",
            3 => "Workstation",
            4 => "Enterprise Server",
            5 => "SOHO Server",
            6 => "Appliance",
            7 => "Perf Server",
            8 => "Tablet",
            _ => "Unspecified",
        }
    }

    /// Returns `Some(true)` if FADT confirms an i8042 PS/2 controller, `Some(false)` if absent
    /// (typical on modern MacBooks like A1707), or `None` on ACPI 1.0 tables lacking the field.
    pub const fn has_i8042(&self) -> Option<bool> {
        if !self.present || !self.has_boot_arch {
            None
        } else {
            Some((self.iapc_boot_arch & (1 << 1)) != 0)
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct McfgRegion {
    pub base_phys: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

#[derive(Clone, Default)]
pub struct AcpiSummary {
    pub present: bool,
    pub revision: u8,
    pub oem_id: String,
    pub rsdp_phys: u64,
    pub using_xsdt: bool,
    pub tables: Vec<AcpiTableEntry>,
    pub madt: MadtInfo,
    pub fadt: FadtInfo,
    pub mcfg: Vec<McfgRegion>,
}

static ACPI_SUMMARY: Mutex<Option<AcpiSummary>> = Mutex::new(None);

#[inline]
fn read_le16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_le32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_le64(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

fn is_mapped_range(virt: u64, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = virt.checked_add(len as u64) else {
        return false;
    };
    let mut page = virt & !(PAGE_SIZE as u64 - 1);
    let last_page = (end - 1) & !(PAGE_SIZE as u64 - 1);
    loop {
        if virt_to_phys(page).is_none() {
            return false;
        }
        if page == last_page {
            return true;
        }
        page += PAGE_SIZE as u64;
    }
}

unsafe fn slice_from_phys(phys: u64, len: usize) -> Option<&'static [u8]> {
    if phys == 0 || len == 0 {
        return None;
    }

    // 1. Fast path: already mapped in Limine's HHDM
    let hhdm_virt = phys_to_virt(phys) as u64;
    if is_mapped_range(hhdm_virt, len) {
        return Some(slice::from_raw_parts(hhdm_virt as *const u8, len));
    }

    // 2. Fallback: map ACPI_RECLAIMABLE / ACPI_NVS firmware pages read-only + NX
    let page_mask = PAGE_SIZE as u64 - 1;
    let page_off = (phys & page_mask) as usize;
    let phys_start = phys & !page_mask;
    let phys_end = phys.checked_add(len as u64)?.checked_add(page_mask)? & !page_mask;
    let map_bytes = phys_end.checked_sub(phys_start)?;
    let pages = (map_bytes / PAGE_SIZE as u64) as usize;

    let va_base = ACPI_NEXT_VA.fetch_add(map_bytes, Ordering::SeqCst);
    if va_base
        .checked_add(map_bytes)
        .map_or(true, |end| end > ACPI_MAP_LIMIT)
    {
        return None;
    }

    let ro_nx = PageFlags::PRESENT | PageFlags::NO_EXECUTE;
    for i in 0..pages {
        let va = va_base + (i * PAGE_SIZE) as u64;
        let pa = phys_start + (i * PAGE_SIZE) as u64;
        if map_page(va, pa, ro_nx).is_err() {
            return None;
        }
    }

    Some(slice::from_raw_parts(
        (va_base + page_off as u64) as *const u8,
        len,
    ))
}

fn checksum_valid(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b)) == 0
}

fn parse_oem_id(raw: &[u8]) -> String {
    let s = core::str::from_utf8(raw).unwrap_or("").trim();
    if s.is_empty() {
        String::from("UNKNOWN")
    } else {
        String::from(s)
    }
}

fn parse_madt(table: &[u8]) -> MadtInfo {
    if table.len() < 44 {
        return MadtInfo::default();
    }
    let mut info = MadtInfo {
        present: true,
        lapic_phys: read_le32(table, 36) as u64,
        has_legacy_pic: (read_le32(table, 40) & 1) != 0,
        cpu_count: 0,
        ioapic_count: 0,
        ioapic_phys: 0,
        iso_count: 0,
    };

    let mut off = 44usize;
    while off + 2 <= table.len() {
        let rec_type = table[off];
        let rec_len = table[off + 1] as usize;
        if rec_len < 2 || off + rec_len > table.len() {
            break;
        }
        let rec = &table[off..off + rec_len];
        match rec_type {
            0 if rec_len >= 8 => {
                // Processor Local APIC: bit 0 = Enabled, bit 1 = Online Capable
                let flags = read_le32(rec, 4);
                if (flags & 0x03) != 0 {
                    info.cpu_count += 1;
                }
            }
            1 if rec_len >= 12 => {
                // I/O APIC
                if info.ioapic_count == 0 {
                    info.ioapic_phys = read_le32(rec, 4);
                }
                info.ioapic_count += 1;
            }
            2 if rec_len >= 10 => {
                // Interrupt Source Override
                info.iso_count += 1;
            }
            5 if rec_len >= 12 => {
                // 64-bit Local APIC Address Override
                info.lapic_phys = read_le64(rec, 4);
            }
            _ => {}
        }
        off += rec_len;
    }

    info
}

fn parse_fadt(table: &[u8]) -> FadtInfo {
    if table.len() < 80 {
        return FadtInfo::default();
    }
    let has_boot_arch = table.len() >= 111 && table[8] >= 2;
    let iapc_boot_arch = if has_boot_arch {
        read_le16(table, 109)
    } else {
        0
    };

    FadtInfo {
        present: true,
        pm_profile: table[45],
        sci_irq: read_le16(table, 46),
        pm1a_cnt_blk: read_le32(table, 64),
        pm_tmr_blk: read_le32(table, 76),
        iapc_boot_arch,
        has_boot_arch,
    }
}

fn parse_mcfg(table: &[u8]) -> Vec<McfgRegion> {
    let mut regions = Vec::new();
    if table.len() < 44 {
        return regions;
    }
    let mut off = 44usize;
    while off + 16 <= table.len() {
        regions.push(McfgRegion {
            base_phys: read_le64(table, off),
            segment: read_le16(table, off + 8),
            start_bus: table[off + 10],
            end_bus: table[off + 11],
        });
        off += 16;
    }
    regions
}

/// Parse ACPI RSDP -> XSDT/RSDT -> MADT/FADT/MCFG using Limine's RSDP address.
/// Handles both physical (Limine rev >= 3) and HHDM-virtual (Limine rev < 3) RSDP pointers.
pub fn init(raw_rsdp_addr: u64, hhdm_offset: u64) -> AcpiSummary {
    if raw_rsdp_addr == 0 {
        crate::serial_println!("[ACPI] No RSDP provided by Limine bootloader.");
        return AcpiSummary::default();
    }

    let rsdp_phys = if hhdm_offset != 0 && raw_rsdp_addr >= hhdm_offset {
        raw_rsdp_addr - hhdm_offset
    } else {
        raw_rsdp_addr
    };

    // SAFETY: slice_from_phys maps the read-only firmware RSDP page if not in HHDM.
    let Some(rsdp) = (unsafe { slice_from_phys(rsdp_phys, 36) }) else {
        crate::serial_println!("[ACPI] Failed to map RSDP at phys 0x{:012X}.", rsdp_phys);
        return AcpiSummary::default();
    };
    if &rsdp[0..8] != b"RSD PTR " {
        crate::serial_println!("[ACPI] Invalid RSDP signature at 0x{:012X}.", rsdp_phys);
        return AcpiSummary::default();
    }
    if !checksum_valid(&rsdp[0..20]) {
        crate::serial_println!("[ACPI] RSDP v1 checksum mismatch.");
        return AcpiSummary::default();
    }

    let revision = rsdp[15];
    let oem_id = parse_oem_id(&rsdp[9..15]);
    let rsdt_phys = read_le32(rsdp, 16) as u64;
    let xsdt_phys = if revision >= 2 && checksum_valid(&rsdp[0..36]) {
        read_le64(rsdp, 24)
    } else {
        0
    };

    let (root_phys, using_xsdt) = if xsdt_phys != 0 {
        (xsdt_phys, true)
    } else {
        (rsdt_phys, false)
    };

    let mut summary = AcpiSummary {
        present: true,
        revision,
        oem_id,
        rsdp_phys,
        using_xsdt,
        tables: Vec::new(),
        madt: MadtInfo::default(),
        fadt: FadtInfo::default(),
        mcfg: Vec::new(),
    };

    // Read root XSDT/RSDT header (36 bytes), then full table
    let Some(root_hdr) = (unsafe { slice_from_phys(root_phys, 36) }) else {
        crate::serial_println!(
            "[ACPI] Failed to read root SDT header at 0x{:012X}.",
            root_phys
        );
        *ACPI_SUMMARY.lock() = Some(summary.clone());
        return summary;
    };
    let root_len = read_le32(root_hdr, 4) as usize;
    if root_len < 36 || root_len > 65_536 {
        crate::serial_println!("[ACPI] Implausible root SDT length {}.", root_len);
        *ACPI_SUMMARY.lock() = Some(summary.clone());
        return summary;
    }
    let Some(root_table) = (unsafe { slice_from_phys(root_phys, root_len) }) else {
        *ACPI_SUMMARY.lock() = Some(summary.clone());
        return summary;
    };

    let entry_size = if using_xsdt { 8usize } else { 4usize };
    let entry_count = (root_len - 36) / entry_size;

    for i in 0..entry_count {
        let off = 36 + i * entry_size;
        let tbl_phys = if using_xsdt {
            read_le64(root_table, off)
        } else {
            read_le32(root_table, off) as u64
        };
        let Some(hdr) = (unsafe { slice_from_phys(tbl_phys, 36) }) else {
            continue;
        };
        let tbl_len = read_le32(hdr, 4) as usize;
        if tbl_len < 36 || tbl_len > 262_144 {
            continue;
        }
        let Some(tbl) = (unsafe { slice_from_phys(tbl_phys, tbl_len) }) else {
            continue;
        };

        let mut sig = [0u8; 4];
        sig.copy_from_slice(&tbl[0..4]);
        let ok = checksum_valid(tbl);
        let entry = AcpiTableEntry {
            signature: sig,
            length: tbl_len as u32,
            revision: tbl[8],
            oem_id: parse_oem_id(&tbl[10..16]),
            phys_addr: tbl_phys,
            checksum_ok: ok,
        };

        if ok {
            match &sig {
                b"APIC" => summary.madt = parse_madt(tbl),
                b"FACP" => summary.fadt = parse_fadt(tbl),
                b"MCFG" => summary.mcfg = parse_mcfg(tbl),
                _ => {}
            }
        }
        summary.tables.push(entry);
    }

    crate::serial_println!(
        "[ACPI] RSDP rev={} OEM='{}' ({} @ 0x{:012X}): {} table(s) parsed",
        summary.revision,
        summary.oem_id,
        if summary.using_xsdt { "XSDT" } else { "RSDT" },
        root_phys,
        summary.tables.len()
    );
    if summary.madt.present {
        crate::serial_println!(
            "[ACPI]   MADT: {} CPU(s) | LAPIC=0x{:08X} | IOAPIC={} (0x{:08X}) | ISOs={} | PIC={}",
            summary.madt.cpu_count,
            summary.madt.lapic_phys,
            summary.madt.ioapic_count,
            summary.madt.ioapic_phys,
            summary.madt.iso_count,
            if summary.madt.has_legacy_pic {
                "8259"
            } else {
                "NONE"
            }
        );
    }
    if summary.fadt.present {
        let i8042_str = match summary.fadt.has_i8042() {
            Some(true) => "YES",
            Some(false) => "NO (USB/SPI required)",
            None => "ACPIv1",
        };
        crate::serial_println!(
            "[ACPI]   FADT: profile={} | SCI=IRQ{} | PM_TMR=0x{:04X} | PM1a=0x{:04X} | i8042={}",
            summary.fadt.profile_name(),
            summary.fadt.sci_irq,
            summary.fadt.pm_tmr_blk,
            summary.fadt.pm1a_cnt_blk,
            i8042_str
        );
    }
    for m in &summary.mcfg {
        crate::serial_println!(
            "[ACPI]   MCFG: PCIe ECAM=0x{:012X} seg={} buses {:02X}..{:02X}",
            m.base_phys,
            m.segment,
            m.start_bus,
            m.end_bus
        );
    }

    *ACPI_SUMMARY.lock() = Some(summary.clone());
    summary
}

pub fn summary() -> Option<AcpiSummary> {
    ACPI_SUMMARY.lock().clone()
}
