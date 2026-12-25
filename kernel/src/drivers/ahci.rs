use alloc::string::String;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::arch::x86_64::memory::{
    alloc_zeroed_frame, map_page, phys_to_virt, PageFlags, PAGE_SIZE,
};
use crate::drivers::pci;

const AHCI_MMIO_VA: u64 = 0xFFFF_9810_0000_0000;
pub const SECTOR_SIZE: usize = 512;
const MAX_DMA_SECTORS: usize = PAGE_SIZE / SECTOR_SIZE;

const HBA_GHC: usize = 0x04;
const HBA_PI: usize = 0x0C;
const HBA_VS: usize = 0x10;
const GHC_AE: u32 = 1 << 31;

const PORT_CLB: usize = 0x00;
const PORT_CLBU: usize = 0x04;
const PORT_FB: usize = 0x08;
const PORT_FBU: usize = 0x0C;
const PORT_IS: usize = 0x10;
const PORT_CMD: usize = 0x18;
const PORT_TFD: usize = 0x20;
const PORT_SIG: usize = 0x24;
const PORT_SSTS: usize = 0x28;
const PORT_SERR: usize = 0x30;
const PORT_CI: usize = 0x38;

const PORT_CMD_ST: u32 = 1 << 0;
const PORT_CMD_FRE: u32 = 1 << 4;
const PORT_CMD_FR: u32 = 1 << 14;
const PORT_CMD_CR: u32 = 1 << 15;
const PORT_IS_TFES: u32 = 1 << 30;
const PORT_TFD_DRQ: u32 = 1 << 3;
const PORT_TFD_BSY: u32 = 1 << 7;

const SATA_SIG_ATA: u32 = 0x0000_0101;
const SATA_SIG_ATAPI: u32 = 0xEB14_0101;

const FIS_TYPE_REG_H2D: u8 = 0x27;
const ATA_CMD_READ_DMA_EX: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EX: u8 = 0x35;
const ATA_CMD_IDENTIFY: u8 = 0xEC;

#[repr(C)]
struct HbaCmdHeader {
    flags: u16,
    prdtl: u16,
    prdbc: u32,
    ctba: u32,
    ctbau: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct HbaPrdtEntry {
    dba: u32,
    dbau: u32,
    reserved: u32,
    dbc: u32,
}

#[repr(C)]
struct FisRegH2D {
    fis_type: u8,
    pmport_c: u8,
    command: u8,
    featurel: u8,
    lba0: u8,
    lba1: u8,
    lba2: u8,
    device: u8,
    lba3: u8,
    lba4: u8,
    lba5: u8,
    featureh: u8,
    countl: u8,
    counth: u8,
    icc: u8,
    control: u8,
    reserved: [u8; 4],
}

#[derive(Clone)]
pub struct AhciDriveInfo {
    pub port: u8,
    pub model: String,
    pub sectors: u64,
    pub size_mb: u64,
    pub abar_phys: u64,
    pub version_major: u16,
    pub version_minor: u16,
    pub reads: u64,
    pub writes: u64,
}

struct AhciController {
    abar_phys: u64,
    version_major: u16,
    version_minor: u16,
    port: u8,
    model: String,
    sectors: u64,
    clb_phys: u64,
    ctba_phys: u64,
    dma_buf_phys: u64,
    reads: u64,
    writes: u64,
}

static AHCI: Mutex<Option<AhciController>> = Mutex::new(None);

#[inline]
unsafe fn hba_read(offset: usize) -> u32 {
    read_volatile((AHCI_MMIO_VA as usize + offset) as *const u32)
}

#[inline]
unsafe fn hba_write(offset: usize, val: u32) {
    write_volatile((AHCI_MMIO_VA as usize + offset) as *mut u32, val);
}

#[inline]
fn port_offset(port: u8, reg: usize) -> usize {
    0x100 + (port as usize) * 0x80 + reg
}

#[inline]
unsafe fn port_read(port: u8, reg: usize) -> u32 {
    hba_read(port_offset(port, reg))
}

#[inline]
unsafe fn port_write(port: u8, reg: usize, val: u32) {
    hba_write(port_offset(port, reg), val);
}

unsafe fn stop_port(port: u8) -> bool {
    let mut cmd = port_read(port, PORT_CMD);
    cmd &= !(PORT_CMD_ST | PORT_CMD_FRE);
    port_write(port, PORT_CMD, cmd);

    for _ in 0..1_000_000 {
        let cur = port_read(port, PORT_CMD);
        if (cur & (PORT_CMD_FR | PORT_CMD_CR)) == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn start_port(port: u8) -> bool {
    for _ in 0..1_000_000 {
        if (port_read(port, PORT_CMD) & PORT_CMD_CR) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let mut cmd = port_read(port, PORT_CMD);
    cmd |= PORT_CMD_FRE;
    port_write(port, PORT_CMD, cmd);
    cmd |= PORT_CMD_ST;
    port_write(port, PORT_CMD, cmd);
    true
}

unsafe fn exec_dma_cmd(
    port: u8,
    clb_phys: u64,
    ctba_phys: u64,
    dma_buf_phys: u64,
    ata_cmd: u8,
    is_write: bool,
    lba: u64,
    sector_count: u16,
) -> Result<(), &'static str> {
    let byte_count = (sector_count as usize) * SECTOR_SIZE;
    if byte_count == 0 || byte_count > PAGE_SIZE {
        return Err("AHCI DMA transfer exceeds 4 KiB bounce page");
    }

    for _ in 0..1_000_000 {
        if (port_read(port, PORT_TFD) & (PORT_TFD_BSY | PORT_TFD_DRQ)) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    if (port_read(port, PORT_TFD) & (PORT_TFD_BSY | PORT_TFD_DRQ)) != 0 {
        return Err("AHCI port busy timeout");
    }

    port_write(port, PORT_IS, u32::MAX);
    port_write(port, PORT_SERR, u32::MAX);

    let ct_virt = phys_to_virt(ctba_phys);
    core::ptr::write_bytes(ct_virt, 0, 256);

    let fis = &mut *(ct_virt as *mut FisRegH2D);
    fis.fis_type = FIS_TYPE_REG_H2D;
    fis.pmport_c = 1 << 7;
    fis.command = ata_cmd;
    fis.lba0 = (lba & 0xFF) as u8;
    fis.lba1 = ((lba >> 8) & 0xFF) as u8;
    fis.lba2 = ((lba >> 16) & 0xFF) as u8;
    fis.device = if ata_cmd == ATA_CMD_IDENTIFY { 0 } else { 1 << 6 };
    fis.lba3 = ((lba >> 24) & 0xFF) as u8;
    fis.lba4 = ((lba >> 32) & 0xFF) as u8;
    fis.lba5 = ((lba >> 40) & 0xFF) as u8;
    fis.countl = (sector_count & 0xFF) as u8;
    fis.counth = ((sector_count >> 8) & 0xFF) as u8;

    let prdt = &mut *(ct_virt.add(0x80) as *mut HbaPrdtEntry);
    prdt.dba = (dma_buf_phys & 0xFFFF_FFFF) as u32;
    prdt.dbau = (dma_buf_phys >> 32) as u32;
    prdt.reserved = 0;
    prdt.dbc = ((byte_count as u32) - 1) & 0x003F_FFFF;

    let hdr = &mut *(phys_to_virt(clb_phys) as *mut HbaCmdHeader);
    let mut flags: u16 = 5;
    if is_write {
        flags |= 1 << 6;
    }
    hdr.flags = flags;
    hdr.prdtl = 1;
    hdr.prdbc = 0;
    hdr.ctba = (ctba_phys & 0xFFFF_FFFF) as u32;
    hdr.ctbau = (ctba_phys >> 32) as u32;

    fence(Ordering::SeqCst);
    port_write(port, PORT_CI, 1);

    for _ in 0..5_000_000 {
        let ci = port_read(port, PORT_CI);
        let is = port_read(port, PORT_IS);
        if (is & PORT_IS_TFES) != 0 {
            return Err("AHCI task file error (TFES)");
        }
        if (ci & 1) == 0 {
            fence(Ordering::SeqCst);
            return Ok(());
        }
        core::hint::spin_loop();
    }

    Err("AHCI command completion timeout")
}

fn parse_identify_info(buf: &[u8; SECTOR_SIZE]) -> (String, u64) {
    let mut raw_model = [0u8; 40];
    for w in 0..20usize {
        let base = 54 + w * 2;
        raw_model[w * 2] = buf[base + 1];
        raw_model[w * 2 + 1] = buf[base];
    }
    let model = core::str::from_utf8(&raw_model)
        .unwrap_or("SATA Disk")
        .trim();
    let model_str = if model.is_empty() {
        String::from("SATA Disk")
    } else {
        String::from(model)
    };

    let sectors_48 = u64::from_le_bytes([
        buf[200], buf[201], buf[202], buf[203],
        buf[204], buf[205], buf[206], buf[207],
    ]);
    let sectors = if sectors_48 != 0 {
        sectors_48
    } else {
        u32::from_le_bytes([buf[120], buf[121], buf[122], buf[123]]) as u64
    };

    (model_str, sectors)
}

pub fn init() -> Option<AhciDriveInfo> {
    let dev = pci::find_ahci()?;
    let abar_phys = dev.abar_phys();
    if abar_phys == 0 {
        crate::serial_println!("[AHCI] Controller has empty ABAR (BAR5=0); skipping.");
        return None;
    }

    pci::enable_bus_mastering(&dev);

    let mmio_flags = PageFlags::PRESENT
        | PageFlags::WRITABLE
        | PageFlags::WRITE_THROUGH
        | PageFlags::NO_CACHE
        | PageFlags::NO_EXECUTE;
    for page_idx in 0..2u64 {
        let va = AHCI_MMIO_VA + page_idx * (PAGE_SIZE as u64);
        let pa = abar_phys + page_idx * (PAGE_SIZE as u64);
        if let Err(err) = map_page(va, pa, mmio_flags) {
            crate::serial_println!("[AHCI] Failed to map ABAR page {}: {:?}", page_idx, err);
            return None;
        }
    }

    let (ver_major, ver_minor, ata_port) = unsafe {
        let ghc = hba_read(HBA_GHC);
        if (ghc & GHC_AE) == 0 {
            hba_write(HBA_GHC, ghc | GHC_AE);
        }

        let vs = hba_read(HBA_VS);
        let v_maj = ((vs >> 16) & 0xFFFF) as u16;
        let v_min = (vs & 0xFFFF) as u16;
        let pi = hba_read(HBA_PI);

        let mut found_ata: Option<u8> = None;
        for port in 0..32u8 {
            if (pi & (1u32 << port)) == 0 {
                continue;
            }
            let ssts = port_read(port, PORT_SSTS);
            let det = ssts & 0x0F;
            let ipm = (ssts >> 8) & 0x0F;
            if det != 3 || ipm != 1 {
                continue;
            }

            let sig = port_read(port, PORT_SIG);
            match sig {
                SATA_SIG_ATA => {
                    crate::serial_println!(
                        "[AHCI] Port {}: SATA hard disk detected (sig=0x{:08X})",
                        port,
                        sig
                    );
                    if found_ata.is_none() {
                        found_ata = Some(port);
                    }
                }
                SATA_SIG_ATAPI => {
                    crate::serial_println!(
                        "[AHCI] Port {}: SATAPI optical drive (CD-ROM ISO)",
                        port
                    );
                }
                _ => crate::serial_println!(
                    "[AHCI] Port {}: SATA device sig=0x{:08X}",
                    port,
                    sig
                ),
            }
        }
        (v_maj, v_min, found_ata)
    };

    let Some(port) = ata_port else {
        crate::serial_println!(
            "[AHCI] HBA v{}.{} online at 0x{:08X}, but no SATA ATA disk attached.",
            ver_major,
            ver_minor,
            abar_phys
        );
        return None;
    };

    let clb_phys = alloc_zeroed_frame()?;
    let ctba_phys = alloc_zeroed_frame()?;
    let dma_buf_phys = alloc_zeroed_frame()?;
    let fb_phys = clb_phys + 0x400;

    unsafe {
        if !stop_port(port) {
            crate::serial_println!("[AHCI] Failed to quiesce port {}", port);
            return None;
        }
        port_write(port, PORT_CLB, (clb_phys & 0xFFFF_FFFF) as u32);
        port_write(port, PORT_CLBU, (clb_phys >> 32) as u32);
        port_write(port, PORT_FB, (fb_phys & 0xFFFF_FFFF) as u32);
        port_write(port, PORT_FBU, (fb_phys >> 32) as u32);
        port_write(port, PORT_IS, u32::MAX);
        port_write(port, PORT_SERR, u32::MAX);
        let _ = start_port(port);

        if let Err(err) = exec_dma_cmd(
            port,
            clb_phys,
            ctba_phys,
            dma_buf_phys,
            ATA_CMD_IDENTIFY,
            false,
            0,
            1,
        ) {
            crate::serial_println!("[AHCI] IDENTIFY failed on port {}: {}", port, err);
            return None;
        }
    }

    let mut id_buf = [0u8; SECTOR_SIZE];
    unsafe {
        core::ptr::copy_nonoverlapping(
            phys_to_virt(dma_buf_phys),
            id_buf.as_mut_ptr(),
            SECTOR_SIZE,
        );
    }
    let (model, sectors) = parse_identify_info(&id_buf);
    let size_mb = (sectors.saturating_mul(SECTOR_SIZE as u64)) / (1024 * 1024);

    crate::serial_println!(
        "[AHCI] Online (v{}.{} ABAR=0x{:08X} -> 0x{:016X}): Port {} '{}' ({} sectors = {} MiB)",
        ver_major,
        ver_minor,
        abar_phys,
        AHCI_MMIO_VA,
        port,
        model,
        sectors,
        size_mb
    );

    let ctrl = AhciController {
        abar_phys,
        version_major: ver_major,
        version_minor: ver_minor,
        port,
        model: model.clone(),
        sectors,
        clb_phys,
        ctba_phys,
        dma_buf_phys,
        reads: 0,
        writes: 0,
    };
    *AHCI.lock() = Some(ctrl);

    Some(AhciDriveInfo {
        port,
        model,
        sectors,
        size_mb,
        abar_phys,
        version_major: ver_major,
        version_minor: ver_minor,
        reads: 0,
        writes: 0,
    })
}

pub fn info() -> Option<AhciDriveInfo> {
    let guard = AHCI.lock();
    let c = guard.as_ref()?;
    Some(AhciDriveInfo {
        port: c.port,
        model: c.model.clone(),
        sectors: c.sectors,
        size_mb: (c.sectors.saturating_mul(SECTOR_SIZE as u64)) / (1024 * 1024),
        abar_phys: c.abar_phys,
        version_major: c.version_major,
        version_minor: c.version_minor,
        reads: c.reads,
        writes: c.writes,
    })
}

pub fn read_sectors(lba: u64, count: u16, dst: &mut [u8]) -> Result<(), &'static str> {
    let needed = (count as usize) * SECTOR_SIZE;
    if count == 0 || dst.len() < needed {
        return Err("Invalid read_sectors buffer length");
    }

    let mut guard = AHCI.lock();
    let c = guard.as_mut().ok_or("No AHCI SATA disk online")?;
    if lba.saturating_add(count as u64) > c.sectors {
        return Err("LBA out of range");
    }

    let mut remaining = count as usize;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(MAX_DMA_SECTORS);
        unsafe {
            exec_dma_cmd(
                c.port,
                c.clb_phys,
                c.ctba_phys,
                c.dma_buf_phys,
                ATA_CMD_READ_DMA_EX,
                false,
                cur_lba,
                chunk as u16,
            )?;
            core::ptr::copy_nonoverlapping(
                phys_to_virt(c.dma_buf_phys),
                dst.as_mut_ptr().add(offset),
                chunk * SECTOR_SIZE,
            );
        }
        c.reads += chunk as u64;
        cur_lba += chunk as u64;
        offset += chunk * SECTOR_SIZE;
        remaining -= chunk;
    }

    Ok(())
}

pub fn write_sectors(lba: u64, count: u16, src: &[u8]) -> Result<(), &'static str> {
    let needed = (count as usize) * SECTOR_SIZE;
    if count == 0 || src.len() < needed {
        return Err("Invalid write_sectors buffer length");
    }

    let mut guard = AHCI.lock();
    let c = guard.as_mut().ok_or("No AHCI SATA disk online")?;
    if lba.saturating_add(count as u64) > c.sectors {
        return Err("LBA out of range");
    }

    let mut remaining = count as usize;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(MAX_DMA_SECTORS);
        unsafe {
            core::ptr::copy_nonoverlapping(
                src.as_ptr().add(offset),
                phys_to_virt(c.dma_buf_phys),
                chunk * SECTOR_SIZE,
            );
            exec_dma_cmd(
                c.port,
                c.clb_phys,
                c.ctba_phys,
                c.dma_buf_phys,
                ATA_CMD_WRITE_DMA_EX,
                true,
                cur_lba,
                chunk as u16,
            )?;
        }
        c.writes += chunk as u64;
        cur_lba += chunk as u64;
        offset += chunk * SECTOR_SIZE;
        remaining -= chunk;
    }

    Ok(())
}
