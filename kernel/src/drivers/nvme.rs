use alloc::string::String;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::arch::x86_64::memory::{
    alloc_zeroed_frame, map_page, phys_to_virt, PageFlags, PAGE_SIZE,
};
use crate::drivers::pci;

const NVME_MMIO_VA: u64 = 0xFFFF_9840_0000_0000;
const NVME_MMIO_PAGES: usize = 4;

const REG_CAP: usize = 0x00;
const REG_VS: usize = 0x08;
const REG_CC: usize = 0x14;
const REG_CSTS: usize = 0x1C;
const REG_AQA: usize = 0x24;
const REG_ASQ: usize = 0x28;
const REG_ACQ: usize = 0x30;

const CC_EN: u32 = 1 << 0;
const CC_IOSQES_64B: u32 = 6 << 16;
const CC_IOCQES_16B: u32 = 4 << 20;
const CSTS_RDY: u32 = 1 << 0;
const CSTS_CFS: u32 = 1 << 1;

const ADMIN_CREATE_IO_SQ: u8 = 0x01;
const ADMIN_CREATE_IO_CQ: u8 = 0x05;
const ADMIN_IDENTIFY: u8 = 0x06;
const NVM_CMD_WRITE: u8 = 0x01;
const NVM_CMD_READ: u8 = 0x02;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmeSqe {
    cdw0: u32,
    nsid: u32,
    rsvd: u64,
    mptr: u64,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
    cdw13: u32,
    cdw14: u32,
    cdw15: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NvmeCqe {
    dw0: u32,
    dw1: u32,
    sq_head: u16,
    sq_id: u16,
    cid: u16,
    status: u16,
}

struct QueuePair {
    qid: u16,
    depth: u16,
    sq_phys: u64,
    cq_phys: u64,
    sq_tail: u16,
    cq_head: u16,
    cq_phase: bool,
    next_cid: u16,
}

impl QueuePair {
    fn new(qid: u16, depth: u16) -> Option<Self> {
        let sq_phys = alloc_zeroed_frame()?;
        let cq_phys = alloc_zeroed_frame()?;
        Some(Self {
            qid,
            depth,
            sq_phys,
            cq_phys,
            sq_tail: 0,
            cq_head: 0,
            cq_phase: true,
            next_cid: 1,
        })
    }

    fn submit_and_wait(
        &mut self,
        mut sqe: NvmeSqe,
        dstrd_bytes: usize,
    ) -> Result<u32, &'static str> {
        let cid = self.next_cid;
        self.next_cid = self.next_cid.wrapping_add(1).max(1);
        sqe.cdw0 = (sqe.cdw0 & 0x0000_FFFF) | ((cid as u32) << 16);

        unsafe {
            let sq_ptr = (phys_to_virt(self.sq_phys) as *mut NvmeSqe).add(self.sq_tail as usize);
            write_volatile(sq_ptr, sqe);
        }

        self.sq_tail = (self.sq_tail + 1) % self.depth;
        fence(Ordering::SeqCst);

        let sq_db = 0x1000 + (2 * self.qid as usize) * dstrd_bytes;
        unsafe {
            write_reg32(sq_db, self.sq_tail as u32);
        }

        for _ in 0..5_000_000u32 {
            let cq_ptr = unsafe {
                (phys_to_virt(self.cq_phys) as *const NvmeCqe).add(self.cq_head as usize)
            };
            let status = unsafe { read_volatile(&(*cq_ptr).status) };
            let phase = (status & 1) != 0;
            if phase == self.cq_phase {
                fence(Ordering::SeqCst);
                let cqe = unsafe { read_volatile(cq_ptr) };

                self.cq_head += 1;
                if self.cq_head == self.depth {
                    self.cq_head = 0;
                    self.cq_phase = !self.cq_phase;
                }

                let cq_db = 0x1000 + (2 * self.qid as usize + 1) * dstrd_bytes;
                unsafe {
                    write_reg32(cq_db, self.cq_head as u32);
                }

                let status_field = cqe.status >> 1;
                if cqe.cid != cid {
                    return Err("NVMe CQE command ID mismatch");
                }
                if status_field != 0 {
                    return Err("NVMe command returned non-zero status");
                }
                return Ok(cqe.dw0);
            }
            core::hint::spin_loop();
        }

        Err("NVMe command completion timeout")
    }
}

#[derive(Clone)]
pub struct NvmeDriveInfo {
    pub version_major: u16,
    pub version_minor: u8,
    pub version_tertiary: u8,
    pub bar0_phys: u64,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub nsid: u32,
    pub block_size: usize,
    pub blocks: u64,
    pub size_mb: u64,
    pub reads: u64,
    pub writes: u64,
}

struct NvmeController {
    bar0_phys: u64,
    version_major: u16,
    version_minor: u8,
    version_tertiary: u8,
    dstrd_bytes: usize,
    #[allow(dead_code)]
    admin_q: QueuePair,
    io_q: QueuePair,
    dma_buf_phys: u64,
    model: String,
    serial: String,
    firmware: String,
    nsid: u32,
    block_size: usize,
    blocks: u64,
    reads: u64,
    writes: u64,
}

static NVME: Mutex<Option<NvmeController>> = Mutex::new(None);

#[inline]
unsafe fn read_reg32(offset: usize) -> u32 {
    read_volatile((NVME_MMIO_VA as usize + offset) as *const u32)
}

#[inline]
unsafe fn write_reg32(offset: usize, val: u32) {
    write_volatile((NVME_MMIO_VA as usize + offset) as *mut u32, val);
}

#[inline]
unsafe fn read_reg64(offset: usize) -> u64 {
    let lo = read_reg32(offset) as u64;
    let hi = read_reg32(offset + 4) as u64;
    (hi << 32) | lo
}

#[inline]
unsafe fn write_reg64(offset: usize, val: u64) {
    write_reg32(offset, (val & 0xFFFF_FFFF) as u32);
    write_reg32(offset + 4, (val >> 32) as u32);
}

fn trim_ascii(raw: &[u8], fallback: &str) -> String {
    let s = core::str::from_utf8(raw).unwrap_or("").trim();
    if s.is_empty() {
        String::from(fallback)
    } else {
        String::from(s)
    }
}

pub fn init() -> Option<NvmeDriveInfo> {
    let dev = pci::find_nvme()?;
    let bar0_phys = pci::read_bar_mmio_64(&dev, 0);
    if bar0_phys == 0 {
        crate::serial_println!("[NVME] Controller has empty BAR0; skipping.");
        return None;
    }

    pci::enable_bus_mastering(&dev);

    let mmio_flags = PageFlags::PRESENT
        | PageFlags::WRITABLE
        | PageFlags::WRITE_THROUGH
        | PageFlags::NO_CACHE
        | PageFlags::NO_EXECUTE;
    for i in 0..NVME_MMIO_PAGES {
        let va = NVME_MMIO_VA + (i * PAGE_SIZE) as u64;
        let pa = (bar0_phys & !0xFFF) + (i * PAGE_SIZE) as u64;
        if map_page(va, pa, mmio_flags).is_err() {
            crate::serial_println!("[NVME] Failed to map BAR0 MMIO page {}.", i);
            return None;
        }
    }

    let (cap, vs) = unsafe { (read_reg64(REG_CAP), read_reg32(REG_VS)) };
    let mqes = ((cap & 0xFFFF) as u16).saturating_add(1);
    let dstrd = ((cap >> 32) & 0x0F) as usize;
    let dstrd_bytes = 4usize << dstrd;
    let mps_min = ((cap >> 48) & 0x0F) as u32;

    if mps_min > 0 {
        crate::serial_println!(
            "[NVME] Unsupported MPSMIN={} (requires >4 KiB pages).",
            mps_min
        );
        return None;
    }

    let ver_major = ((vs >> 16) & 0xFFFF) as u16;
    let ver_minor = ((vs >> 8) & 0xFF) as u8;
    let ver_tert = (vs & 0xFF) as u8;

    unsafe {
        let cc = read_reg32(REG_CC);
        if (cc & CC_EN) != 0 {
            write_reg32(REG_CC, cc & !CC_EN);
        }
        let mut disabled = false;
        for _ in 0..5_000_000u32 {
            if (read_reg32(REG_CSTS) & CSTS_RDY) == 0 {
                disabled = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !disabled {
            crate::serial_println!("[NVME] Controller disable timeout (CSTS.RDY stayed 1).");
            return None;
        }
    }

    let q_depth = mqes.min(64).max(2);
    let mut admin_q = QueuePair::new(0, q_depth)?;
    let io_q = QueuePair::new(1, q_depth)?;
    let dma_buf_phys = alloc_zeroed_frame()?;

    unsafe {
        let aqa = (((q_depth - 1) as u32) << 16) | ((q_depth - 1) as u32);
        write_reg32(REG_AQA, aqa);
        write_reg64(REG_ASQ, admin_q.sq_phys);
        write_reg64(REG_ACQ, admin_q.cq_phys);
        write_reg32(REG_CC, CC_EN | CC_IOSQES_64B | CC_IOCQES_16B);

        let mut ready = false;
        for _ in 0..5_000_000u32 {
            let csts = read_reg32(REG_CSTS);
            if (csts & CSTS_CFS) != 0 {
                crate::serial_println!(
                    "[NVME] Controller Fatal Status (CSTS.CFS=1) during enable."
                );
                return None;
            }
            if (csts & CSTS_RDY) != 0 {
                ready = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !ready {
            crate::serial_println!("[NVME] Controller enable timeout (CSTS.RDY stayed 0).");
            return None;
        }
    }

    unsafe {
        core::ptr::write_bytes(phys_to_virt(dma_buf_phys), 0, PAGE_SIZE);
    }
    let id_ctrl_sqe = NvmeSqe {
        cdw0: ADMIN_IDENTIFY as u32,
        prp1: dma_buf_phys,
        cdw10: 0x01,
        ..Default::default()
    };
    if let Err(e) = admin_q.submit_and_wait(id_ctrl_sqe, dstrd_bytes) {
        crate::serial_println!("[NVME] Identify Controller failed: {}", e);
        return None;
    }

    let (serial, model, firmware) = unsafe {
        let b = core::slice::from_raw_parts(phys_to_virt(dma_buf_phys), PAGE_SIZE);
        (
            trim_ascii(&b[4..24], "UNKNOWN"),
            trim_ascii(&b[24..64], "NVMe SSD"),
            trim_ascii(&b[64..72], "0"),
        )
    };

    unsafe {
        core::ptr::write_bytes(phys_to_virt(dma_buf_phys), 0, PAGE_SIZE);
    }
    let id_ns_sqe = NvmeSqe {
        cdw0: ADMIN_IDENTIFY as u32,
        nsid: 1,
        prp1: dma_buf_phys,
        cdw10: 0x00,
        ..Default::default()
    };
    if let Err(e) = admin_q.submit_and_wait(id_ns_sqe, dstrd_bytes) {
        crate::serial_println!("[NVME] Identify Namespace 1 failed: {}", e);
        return None;
    }

    let (blocks, block_size) = unsafe {
        let b = core::slice::from_raw_parts(phys_to_virt(dma_buf_phys), PAGE_SIZE);
        let nsze = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        let flbas_idx = (b[26] & 0x0F) as usize;
        let lbads = b[128 + flbas_idx * 4 + 2];
        let bsize = if (9..=12).contains(&lbads) {
            1usize << lbads
        } else {
            512usize
        };
        (nsze, bsize)
    };

    if blocks == 0 {
        crate::serial_println!("[NVME] Namespace 1 reported 0 blocks; skipping.");
        return None;
    }

    let create_cq = NvmeSqe {
        cdw0: ADMIN_CREATE_IO_CQ as u32,
        prp1: io_q.cq_phys,
        cdw10: (((q_depth - 1) as u32) << 16) | 1,
        cdw11: 1,
        ..Default::default()
    };
    if let Err(e) = admin_q.submit_and_wait(create_cq, dstrd_bytes) {
        crate::serial_println!("[NVME] Create I/O CQ failed: {}", e);
        return None;
    }

    let create_sq = NvmeSqe {
        cdw0: ADMIN_CREATE_IO_SQ as u32,
        prp1: io_q.sq_phys,
        cdw10: (((q_depth - 1) as u32) << 16) | 1,
        cdw11: (1 << 16) | 1,
        ..Default::default()
    };
    if let Err(e) = admin_q.submit_and_wait(create_sq, dstrd_bytes) {
        crate::serial_println!("[NVME] Create I/O SQ failed: {}", e);
        return None;
    }

    let size_mb = (blocks.saturating_mul(block_size as u64)) / (1024 * 1024);
    crate::serial_println!(
        "[NVME] Online (v{}.{}.{} BAR0=0x{:012X} -> 0x{:016X}): '{}' SN={} FW={} | NS1: {} blocks x {}B = {} MiB",
        ver_major, ver_minor, ver_tert, bar0_phys, NVME_MMIO_VA,
        model, serial, firmware, blocks, block_size, size_mb
    );

    let info = NvmeDriveInfo {
        version_major: ver_major,
        version_minor: ver_minor,
        version_tertiary: ver_tert,
        bar0_phys,
        model: model.clone(),
        serial: serial.clone(),
        firmware: firmware.clone(),
        nsid: 1,
        block_size,
        blocks,
        size_mb,
        reads: 0,
        writes: 0,
    };

    *NVME.lock() = Some(NvmeController {
        bar0_phys,
        version_major: ver_major,
        version_minor: ver_minor,
        version_tertiary: ver_tert,
        dstrd_bytes,
        admin_q,
        io_q,
        dma_buf_phys,
        model,
        serial,
        firmware,
        nsid: 1,
        block_size,
        blocks,
        reads: 0,
        writes: 0,
    });

    Some(info)
}

pub fn info() -> Option<NvmeDriveInfo> {
    let guard = NVME.lock();
    let c = guard.as_ref()?;
    Some(NvmeDriveInfo {
        version_major: c.version_major,
        version_minor: c.version_minor,
        version_tertiary: c.version_tertiary,
        bar0_phys: c.bar0_phys,
        model: c.model.clone(),
        serial: c.serial.clone(),
        firmware: c.firmware.clone(),
        nsid: c.nsid,
        block_size: c.block_size,
        blocks: c.blocks,
        size_mb: (c.blocks.saturating_mul(c.block_size as u64)) / (1024 * 1024),
        reads: c.reads,
        writes: c.writes,
    })
}

pub fn read_blocks(lba: u64, count: u16, dst: &mut [u8]) -> Result<(), &'static str> {
    let mut guard = NVME.lock();
    let c = guard.as_mut().ok_or("No NVMe SSD online")?;
    let bsize = c.block_size;
    let needed = (count as usize).saturating_mul(bsize);
    if count == 0 || dst.len() < needed {
        return Err("Invalid NVMe read_blocks buffer length");
    }
    if lba.saturating_add(count as u64) > c.blocks {
        return Err("NVMe LBA out of range");
    }

    let max_chunk = (PAGE_SIZE / bsize).max(1);
    let mut remaining = count as usize;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(max_chunk);
        let sqe = NvmeSqe {
            cdw0: NVM_CMD_READ as u32,
            nsid: c.nsid,
            prp1: c.dma_buf_phys,
            cdw10: (cur_lba & 0xFFFF_FFFF) as u32,
            cdw11: (cur_lba >> 32) as u32,
            cdw12: (chunk as u32) - 1,
            ..Default::default()
        };
        c.io_q.submit_and_wait(sqe, c.dstrd_bytes)?;
        unsafe {
            core::ptr::copy_nonoverlapping(
                phys_to_virt(c.dma_buf_phys),
                dst.as_mut_ptr().add(offset),
                chunk * bsize,
            );
        }
        c.reads += chunk as u64;
        cur_lba += chunk as u64;
        offset += chunk * bsize;
        remaining -= chunk;
    }
    Ok(())
}

pub fn write_blocks(lba: u64, count: u16, src: &[u8]) -> Result<(), &'static str> {
    let mut guard = NVME.lock();
    let c = guard.as_mut().ok_or("No NVMe SSD online")?;
    let bsize = c.block_size;
    let needed = (count as usize).saturating_mul(bsize);
    if count == 0 || src.len() < needed {
        return Err("Invalid NVMe write_blocks buffer length");
    }
    if lba.saturating_add(count as u64) > c.blocks {
        return Err("NVMe LBA out of range");
    }

    let max_chunk = (PAGE_SIZE / bsize).max(1);
    let mut remaining = count as usize;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(max_chunk);
        unsafe {
            core::ptr::copy_nonoverlapping(
                src.as_ptr().add(offset),
                phys_to_virt(c.dma_buf_phys),
                chunk * bsize,
            );
        }
        let sqe = NvmeSqe {
            cdw0: NVM_CMD_WRITE as u32,
            nsid: c.nsid,
            prp1: c.dma_buf_phys,
            cdw10: (cur_lba & 0xFFFF_FFFF) as u32,
            cdw11: (cur_lba >> 32) as u32,
            cdw12: (chunk as u32) - 1,
            ..Default::default()
        };
        c.io_q.submit_and_wait(sqe, c.dstrd_bytes)?;
        c.writes += chunk as u64;
        cur_lba += chunk as u64;
        offset += chunk * bsize;
        remaining -= chunk;
    }
    Ok(())
}
