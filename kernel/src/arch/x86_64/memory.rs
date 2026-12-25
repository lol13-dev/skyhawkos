use alloc::boxed::Box;
use alloc::vec::Vec;
use bitflags::bitflags;
use core::arch::asm;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use limine::memory_map::EntryType;
use limine::response::MemoryMapResponse;
use linked_list_allocator::LockedHeap;
use spin::Mutex;

use super::{skyhawk_rdmsr_raw, skyhawk_read_cr3};

pub const PAGE_SIZE: usize = 4096;
const PAGE_SHIFT: u64 = 12;
const PHYS_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

/// Higher-half kernel heap region (PML4 index 288: well above HHDM, below -2 GiB kernel).
pub const HEAP_START: u64 = 0xFFFF_9000_0000_0000;
pub const HEAP_SIZE: usize = 16 * 1024 * 1024; // 16 MiB heap (supports 1280x800 double-buffer)

const MSR_EFER: u32 = 0xC000_0080;
const EFER_NXE_BIT: u64 = 1 << 11;

bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct PageFlags: u64 {
        const PRESENT       = 1 << 0;
        const WRITABLE      = 1 << 1;
        const USER          = 1 << 2;
        const WRITE_THROUGH = 1 << 3;
        const NO_CACHE      = 1 << 4;
        const HUGE_PAGE     = 1 << 7;
        const GLOBAL        = 1 << 8;
        const NO_EXECUTE    = 1 << 63;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    NotInitialized,
    UnalignedAddress,
    InvalidUserAddress,
    OutOfMemory,
    AlreadyMapped,
    NotMapped,
    HugePageConflict,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Default)]
pub struct MemoryReport {
    pub initialized: bool,
    pub cr3_phys: u64,
    pub total_frames: usize,
    pub free_frames: usize,
    pub heap_start: u64,
    pub heap_size_kb: usize,
    pub heap_verified: bool,
}

#[global_allocator]
static KERNEL_HEAP: LockedHeap = LockedHeap::empty();

static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);
static KERNEL_CR3: AtomicU64 = AtomicU64::new(0);
static NX_SUPPORTED: AtomicBool = AtomicBool::new(false);
static PMM: Mutex<Option<BitmapFrameAllocator>> = Mutex::new(None);
static VMM_LOCK: Mutex<()> = Mutex::new(());

#[inline]
const fn align_up(addr: u64, align: u64) -> u64 {
    (addr + align - 1) & !(align - 1)
}

#[inline]
const fn align_down(addr: u64, align: u64) -> u64 {
    addr & !(align - 1)
}

#[inline]
pub fn phys_to_virt(phys: u64) -> *mut u8 {
    (phys.wrapping_add(HHDM_OFFSET.load(Ordering::Acquire))) as *mut u8
}

#[inline]
fn flush_tlb(virt: u64) {
    // SAFETY: Invalidating a single virtual address in the TLB in ring 0 is safe.
    unsafe {
        asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags));
    }
}

#[inline]
fn page_table_mut(phys: u64) -> &'static mut [u64; 512] {
    let ptr = phys_to_virt(phys & PHYS_ADDR_MASK) as *mut [u64; 512];
    // SAFETY: Physical table frame is 4 KiB-aligned and linearly mapped via Limine HHDM.
    unsafe { &mut *ptr }
}

// ============================================================================
// Bitmap Physical Frame Allocator (PMM)
// ============================================================================

struct BitmapFrameAllocator {
    bitmap: &'static mut [u8],
    total_frames: usize,
    usable_frames: usize,
    free_frames: usize,
    next_hint: usize,
}

impl BitmapFrameAllocator {
    fn init_from_limine(hhdm_offset: u64, mmap: &MemoryMapResponse) -> Option<Self> {
        // 1. Discover highest usable physical address to size the frame bitmap.
        let mut highest_usable: u64 = 0;
        for entry in mmap.entries() {
            if entry.entry_type == EntryType::USABLE {
                let end = align_down(entry.base.saturating_add(entry.length), PAGE_SIZE as u64);
                if end > highest_usable {
                    highest_usable = end;
                }
            }
        }

        let total_frames = (highest_usable >> PAGE_SHIFT) as usize;
        if total_frames == 0 {
            return None;
        }

        let bitmap_bytes = (total_frames + 7) / 8;
        let bitmap_aligned = align_up(bitmap_bytes as u64, PAGE_SIZE as u64);

        // 2. Carve the bitmap storage from the first USABLE region >= 0x1000.
        let mut bitmap_phys: Option<u64> = None;
        for entry in mmap.entries() {
            if entry.entry_type != EntryType::USABLE {
                continue;
            }
            let start = align_up(entry.base.max(PAGE_SIZE as u64), PAGE_SIZE as u64);
            let end = align_down(entry.base.saturating_add(entry.length), PAGE_SIZE as u64);
            if end > start && (end - start) >= bitmap_aligned {
                bitmap_phys = Some(start);
                break;
            }
        }

        let bm_phys = bitmap_phys?;
        let bm_virt = (bm_phys.wrapping_add(hhdm_offset)) as *mut u8;

        // SAFETY: Region is verified USABLE, exclusively reserved for the bitmap, and HHDM-mapped.
        let bitmap = unsafe { slice::from_raw_parts_mut(bm_virt, bitmap_bytes) };

        // Start with every frame marked USED (1).
        bitmap.fill(0xFF);

        let mut allocator = Self {
            bitmap,
            total_frames,
            usable_frames: 0,
            free_frames: 0,
            next_hint: 1,
        };

        // 3. Mark all USABLE frames (skipping frame 0) as FREE (0).
        for entry in mmap.entries() {
            if entry.entry_type != EntryType::USABLE {
                continue;
            }
            let start = align_up(entry.base.max(PAGE_SIZE as u64), PAGE_SIZE as u64);
            let end = align_down(entry.base.saturating_add(entry.length), PAGE_SIZE as u64);
            if end <= start {
                continue;
            }
            let first_frame = (start >> PAGE_SHIFT) as usize;
            let last_frame = (end >> PAGE_SHIFT) as usize;
            for frame in first_frame..last_frame.min(total_frames) {
                allocator.mark_free(frame);
                allocator.usable_frames += 1;
            }
        }

        // 4. Re-reserve the frames occupied by the bitmap itself.
        let bm_first = (bm_phys >> PAGE_SHIFT) as usize;
        let bm_count = (bitmap_aligned >> PAGE_SHIFT) as usize;
        for frame in bm_first..(bm_first + bm_count).min(total_frames) {
            allocator.mark_used(frame);
        }

        Some(allocator)
    }

    #[inline]
    fn is_used(&self, frame: usize) -> bool {
        (self.bitmap[frame / 8] & (1 << (frame % 8))) != 0
    }

    #[inline]
    fn mark_used(&mut self, frame: usize) {
        if frame < self.total_frames && !self.is_used(frame) {
            self.bitmap[frame / 8] |= 1 << (frame % 8);
            self.free_frames = self.free_frames.saturating_sub(1);
        }
    }

    #[inline]
    fn mark_free(&mut self, frame: usize) {
        if frame > 0 && frame < self.total_frames && self.is_used(frame) {
            self.bitmap[frame / 8] &= !(1 << (frame % 8));
            self.free_frames += 1;
        }
    }

    fn alloc_frame(&mut self) -> Option<u64> {
        if self.free_frames == 0 {
            return None;
        }

        // Scan forward from next_hint, then wrap around once.
        let start_byte = self.next_hint / 8;
        let total_bytes = self.bitmap.len();

        for pass in 0..2 {
            let (from, to) = if pass == 0 {
                (start_byte, total_bytes)
            } else {
                (0, start_byte)
            };

            for byte_idx in from..to {
                let b = self.bitmap[byte_idx];
                if b == 0xFF {
                    continue;
                }
                for bit in 0..8usize {
                    if (b & (1 << bit)) == 0 {
                        let frame = byte_idx * 8 + bit;
                        if frame == 0 || frame >= self.total_frames {
                            continue;
                        }
                        self.mark_used(frame);
                        self.next_hint = frame + 1;
                        return Some((frame as u64) << PAGE_SHIFT);
                    }
                }
            }
        }

        None
    }

    fn free_frame(&mut self, phys: u64) {
        if (phys & (PAGE_SIZE as u64 - 1)) != 0 {
            return;
        }
        let frame = (phys >> PAGE_SHIFT) as usize;
        if frame == 0 || frame >= self.total_frames {
            return;
        }
        self.mark_free(frame);
        if frame < self.next_hint {
            self.next_hint = frame;
        }
    }
}

/// Allocate one raw 4 KiB physical frame.
pub fn alloc_frame() -> Option<u64> {
    PMM.lock().as_mut()?.alloc_frame()
}

/// Allocate one 4 KiB physical frame and zero-fill it via HHDM.
pub fn alloc_zeroed_frame() -> Option<u64> {
    let phys = alloc_frame()?;
    // SAFETY: Frame is newly allocated and exclusively owned; HHDM maps all physical RAM.
    unsafe {
        ptr::write_bytes(phys_to_virt(phys), 0, PAGE_SIZE);
    }
    Some(phys)
}

/// Return a 4 KiB physical frame back to the PMM.
#[allow(dead_code)]
pub fn free_frame(phys: u64) {
    if let Some(pmm) = PMM.lock().as_mut() {
        pmm.free_frame(phys);
    }
}

/// Returns the physical address of the boot/kernel PML4 root saved during `memory::init()`.
pub fn kernel_cr3() -> u64 {
    KERNEL_CR3.load(Ordering::Acquire)
}

/// Returns the current number of free 4 KiB physical frames in the PMM.
pub fn free_frame_count() -> usize {
    PMM.lock().as_ref().map(|p| p.free_frames).unwrap_or(0)
}

// ============================================================================
// 4-Level x86_64 Paging VMM (PML4 -> PDPT -> PD -> PT)
// ============================================================================

#[inline]
fn sanitize_flags(mut flags: PageFlags) -> PageFlags {
    if !NX_SUPPORTED.load(Ordering::Relaxed) {
        flags.remove(PageFlags::NO_EXECUTE);
    }
    flags
}

fn ensure_next_table(entry: &mut u64, allow_user: bool) -> Result<u64, MapError> {
    if (*entry & PageFlags::PRESENT.bits()) != 0 {
        if (*entry & PageFlags::HUGE_PAGE.bits()) != 0 {
            return Err(MapError::HugePageConflict);
        }
        if allow_user && (*entry & PageFlags::USER.bits()) == 0 {
            *entry |= PageFlags::USER.bits();
        }
        return Ok(*entry & PHYS_ADDR_MASK);
    }

    let new_table_phys = alloc_zeroed_frame().ok_or(MapError::OutOfMemory)?;
    let mut table_flags = PageFlags::PRESENT | PageFlags::WRITABLE;
    if allow_user {
        table_flags |= PageFlags::USER;
    }
    *entry = (new_table_phys & PHYS_ADDR_MASK) | table_flags.bits();
    Ok(new_table_phys)
}

/// Map a 4 KiB virtual page inside a specific PML4 root (`pml4_phys`).
pub fn map_page_in(
    pml4_phys: u64,
    virt: u64,
    phys: u64,
    flags: PageFlags,
) -> Result<(), MapError> {
    if HHDM_OFFSET.load(Ordering::Acquire) == 0 {
        return Err(MapError::NotInitialized);
    }
    if (virt & 0xFFF) != 0 || (phys & 0xFFF) != 0 {
        return Err(MapError::UnalignedAddress);
    }

    let _guard = VMM_LOCK.lock();
    let pml4_clean = pml4_phys & PHYS_ADDR_MASK;
    let active_cr3 = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
    let allow_user = flags.contains(PageFlags::USER);

    let i4 = ((virt >> 39) & 0x1FF) as usize;
    let i3 = ((virt >> 30) & 0x1FF) as usize;
    let i2 = ((virt >> 21) & 0x1FF) as usize;
    let i1 = ((virt >> 12) & 0x1FF) as usize;

    let pml4 = page_table_mut(pml4_clean);
    let pdpt_phys = ensure_next_table(&mut pml4[i4], allow_user)?;
    let pdpt = page_table_mut(pdpt_phys);
    let pd_phys = ensure_next_table(&mut pdpt[i3], allow_user)?;
    let pd = page_table_mut(pd_phys);
    let pt_phys = ensure_next_table(&mut pd[i2], allow_user)?;
    let pt = page_table_mut(pt_phys);

    if (pt[i1] & PageFlags::PRESENT.bits()) != 0 {
        return Err(MapError::AlreadyMapped);
    }

    let effective = sanitize_flags(flags | PageFlags::PRESENT);
    pt[i1] = (phys & PHYS_ADDR_MASK) | effective.bits();
    if pml4_clean == active_cr3 {
        flush_tlb(virt);
    }

    Ok(())
}

/// Map a 4 KiB virtual page in the active CR3 address space.
pub fn map_page(virt: u64, phys: u64, flags: PageFlags) -> Result<(), MapError> {
    let pml4_phys = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
    map_page_in(pml4_phys, virt, phys, flags)
}

/// Unmap a 4 KiB virtual page inside a specific PML4 root and return its physical frame.
#[allow(dead_code)]
pub fn unmap_page_in(pml4_phys: u64, virt: u64) -> Result<u64, MapError> {
    if HHDM_OFFSET.load(Ordering::Acquire) == 0 {
        return Err(MapError::NotInitialized);
    }
    if (virt & 0xFFF) != 0 {
        return Err(MapError::UnalignedAddress);
    }

    let _guard = VMM_LOCK.lock();
    let pml4_clean = pml4_phys & PHYS_ADDR_MASK;
    let active_cr3 = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;

    let i4 = ((virt >> 39) & 0x1FF) as usize;
    let i3 = ((virt >> 30) & 0x1FF) as usize;
    let i2 = ((virt >> 21) & 0x1FF) as usize;
    let i1 = ((virt >> 12) & 0x1FF) as usize;

    let e4 = page_table_mut(pml4_clean)[i4];
    if (e4 & PageFlags::PRESENT.bits()) == 0 {
        return Err(MapError::NotMapped);
    }
    let e3 = page_table_mut(e4)[i3];
    if (e3 & PageFlags::PRESENT.bits()) == 0 {
        return Err(MapError::NotMapped);
    }
    if (e3 & PageFlags::HUGE_PAGE.bits()) != 0 {
        return Err(MapError::HugePageConflict);
    }
    let e2 = page_table_mut(e3)[i2];
    if (e2 & PageFlags::PRESENT.bits()) == 0 {
        return Err(MapError::NotMapped);
    }
    if (e2 & PageFlags::HUGE_PAGE.bits()) != 0 {
        return Err(MapError::HugePageConflict);
    }

    let pt = page_table_mut(e2);
    let e1 = pt[i1];
    if (e1 & PageFlags::PRESENT.bits()) == 0 {
        return Err(MapError::NotMapped);
    }

    pt[i1] = 0;
    if pml4_clean == active_cr3 {
        flush_tlb(virt);
    }
    Ok(e1 & PHYS_ADDR_MASK)
}

/// Unmap a 4 KiB virtual page in the active CR3 address space.
#[allow(dead_code)]
pub fn unmap_page(virt: u64) -> Result<u64, MapError> {
    let pml4_phys = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
    unmap_page_in(pml4_phys, virt)
}

/// Translate any mapped virtual address inside a specific PML4 root.
pub fn virt_to_phys_in(pml4_phys: u64, virt: u64) -> Option<u64> {
    if HHDM_OFFSET.load(Ordering::Acquire) == 0 {
        return None;
    }

    let _guard = VMM_LOCK.lock();
    let pml4_clean = pml4_phys & PHYS_ADDR_MASK;

    let i4 = ((virt >> 39) & 0x1FF) as usize;
    let i3 = ((virt >> 30) & 0x1FF) as usize;
    let i2 = ((virt >> 21) & 0x1FF) as usize;
    let i1 = ((virt >> 12) & 0x1FF) as usize;

    let e4 = page_table_mut(pml4_clean)[i4];
    if (e4 & PageFlags::PRESENT.bits()) == 0 {
        return None;
    }

    let e3 = page_table_mut(e4)[i3];
    if (e3 & PageFlags::PRESENT.bits()) == 0 {
        return None;
    }
    if (e3 & PageFlags::HUGE_PAGE.bits()) != 0 {
        return Some((e3 & 0x000F_FFFF_C000_0000) + (virt & 0x3FFF_FFFF));
    }

    let e2 = page_table_mut(e3)[i2];
    if (e2 & PageFlags::PRESENT.bits()) == 0 {
        return None;
    }
    if (e2 & PageFlags::HUGE_PAGE.bits()) != 0 {
        return Some((e2 & 0x000F_FFFF_FFE0_0000) + (virt & 0x001F_FFFF));
    }

    let e1 = page_table_mut(e2)[i1];
    if (e1 & PageFlags::PRESENT.bits()) == 0 {
        return None;
    }

    Some((e1 & PHYS_ADDR_MASK) + (virt & 0xFFF))
}

/// Translate any mapped virtual address in the active CR3 address space.
pub fn virt_to_phys(virt: u64) -> Option<u64> {
    let pml4_phys = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
    virt_to_phys_in(pml4_phys, virt)
}

/// Verify that `virt` is mapped in the active `CR3` with `PRESENT | USER` at every
/// paging level, and with `WRITABLE` when `require_write` is true.
pub fn is_user_accessible(virt: u64, require_write: bool) -> bool {
    if HHDM_OFFSET.load(Ordering::Acquire) == 0 {
        return false;
    }

    let _guard = VMM_LOCK.lock();
    let pml4_phys = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
    let required_branch = PageFlags::PRESENT.bits() | PageFlags::USER.bits();
    let required_leaf = if require_write {
        required_branch | PageFlags::WRITABLE.bits()
    } else {
        required_branch
    };

    let i4 = ((virt >> 39) & 0x1FF) as usize;
    let i3 = ((virt >> 30) & 0x1FF) as usize;
    let i2 = ((virt >> 21) & 0x1FF) as usize;
    let i1 = ((virt >> 12) & 0x1FF) as usize;

    let e4 = page_table_mut(pml4_phys)[i4];
    if (e4 & required_branch) != required_branch {
        return false;
    }

    let e3 = page_table_mut(e4)[i3];
    if (e3 & required_branch) != required_branch {
        return false;
    }
    if (e3 & PageFlags::HUGE_PAGE.bits()) != 0 {
        return (e3 & required_leaf) == required_leaf;
    }

    let e2 = page_table_mut(e3)[i2];
    if (e2 & required_branch) != required_branch {
        return false;
    }
    if (e2 & PageFlags::HUGE_PAGE.bits()) != 0 {
        return (e2 & required_leaf) == required_leaf;
    }

    let e1 = page_table_mut(e2)[i1];
    (e1 & required_leaf) == required_leaf
}

// ============================================================================
// Per-Process CR3 Address Space (Isolated Lower Half + Shared Kernel Half)
// ============================================================================

/// Owns a private 4-level page-table root (`PML4`) for one Ring-3 process.
pub struct AddressSpace {
    pml4_phys: u64,
}

impl AddressSpace {
    /// Create a fresh process PML4 with a zeroed lower half and shared kernel upper half.
    pub fn create() -> Option<Self> {
        let k_cr3 = kernel_cr3();
        if k_cr3 == 0 || HHDM_OFFSET.load(Ordering::Acquire) == 0 {
            return None;
        }

        let pml4_phys = alloc_zeroed_frame()?;
        {
            let _guard = VMM_LOCK.lock();
            let src = page_table_mut(k_cr3);
            let dst = page_table_mut(pml4_phys);
            for i in 256..512 {
                dst[i] = src[i] & !PageFlags::USER.bits();
            }
        }

        Some(Self { pml4_phys })
    }

    #[inline]
    pub fn pml4_phys(&self) -> u64 {
        self.pml4_phys
    }

    /// Map a 4 KiB user page into the isolated lower half.
    pub fn map_page(&self, virt: u64, phys: u64, flags: PageFlags) -> Result<(), MapError> {
        if (virt >> 47) != 0 {
            return Err(MapError::InvalidUserAddress);
        }
        map_page_in(self.pml4_phys, virt, phys, flags)
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        let pml4_phys = self.pml4_phys;
        if pml4_phys == 0 || pml4_phys == kernel_cr3() {
            return;
        }

        let active_cr3 = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
        if active_cr3 == pml4_phys {
            crate::serial_println!(
                "[ERR ] Refusing to free active process CR3=0x{:012X}",
                pml4_phys
            );
            return;
        }

        self.pml4_phys = 0;
        let _guard = VMM_LOCK.lock();
        let pml4 = page_table_mut(pml4_phys);

        for i4 in 0..256 {
            let e4 = pml4[i4];
            if (e4 & PageFlags::PRESENT.bits()) == 0 {
                continue;
            }
            let pdpt_phys = e4 & PHYS_ADDR_MASK;
            let pdpt = page_table_mut(pdpt_phys);
            for i3 in 0..512 {
                let e3 = pdpt[i3];
                if (e3 & PageFlags::PRESENT.bits()) == 0
                    || (e3 & PageFlags::HUGE_PAGE.bits()) != 0
                {
                    continue;
                }
                let pd_phys = e3 & PHYS_ADDR_MASK;
                let pd = page_table_mut(pd_phys);
                for i2 in 0..512 {
                    let e2 = pd[i2];
                    if (e2 & PageFlags::PRESENT.bits()) == 0
                        || (e2 & PageFlags::HUGE_PAGE.bits()) != 0
                    {
                        continue;
                    }
                    let pt_phys = e2 & PHYS_ADDR_MASK;
                    let pt = page_table_mut(pt_phys);
                    for i1 in 0..512 {
                        let e1 = pt[i1];
                        if (e1 & PageFlags::PRESENT.bits()) != 0 {
                            free_frame(e1 & PHYS_ADDR_MASK);
                            pt[i1] = 0;
                        }
                    }
                    free_frame(pt_phys);
                    pd[i2] = 0;
                }
                free_frame(pd_phys);
                pdpt[i3] = 0;
            }
            free_frame(pdpt_phys);
            pml4[i4] = 0;
        }

        free_frame(pml4_phys);
    }
}

// ============================================================================
// Subsystem Initialization & Live VMM/Heap Self-Test
// ============================================================================

fn verify_heap_and_vmm() -> bool {
    let heap_phys = match virt_to_phys(HEAP_START) {
        Some(p) if p != 0 => p,
        _ => return false,
    };

    let mut samples: Vec<u64> = Vec::with_capacity(64);
    for i in 0..64u64 {
        samples.push(i.wrapping_mul(0x534B_5948)); // "SKYH"
    }
    let checksum: u64 = samples.iter().fold(0u64, |acc, &x| acc.wrapping_add(x));
    let boxed = Box::new(checksum);

    let ok = *boxed == checksum && samples[63] == 63u64.wrapping_mul(0x534B_5948);
    if ok {
        crate::serial_println!(
            "[VMM ] Heap self-test PASS (HEAP 0x{:016X} -> phys 0x{:012X}, Vec/Box OK)",
            HEAP_START,
            heap_phys
        );
    }
    ok
}

pub fn init(hhdm_offset: u64, mmap: &MemoryMapResponse) -> MemoryReport {
    HHDM_OFFSET.store(hhdm_offset, Ordering::Release);

    // Check whether EFER.NXE is active before tagging heap pages with bit 63 (NX).
    // SAFETY: MSR_EFER (0xC000_0080) is architectural on all 64-bit x86_64 CPUs.
    let efer = unsafe { skyhawk_rdmsr_raw(MSR_EFER) };
    let nx_enabled = (efer & EFER_NXE_BIT) != 0;
    NX_SUPPORTED.store(nx_enabled, Ordering::Relaxed);

    let cr3_phys = unsafe { skyhawk_read_cr3() } & PHYS_ADDR_MASK;
    KERNEL_CR3.store(cr3_phys, Ordering::Release);

    let allocator = match BitmapFrameAllocator::init_from_limine(hhdm_offset, mmap) {
        Some(a) => a,
        None => {
            crate::serial_println!("[ERR ] PMM initialization failed: no usable frames.");
            return MemoryReport::default();
        }
    };

    let total_usable = allocator.usable_frames;
    let initial_free = allocator.free_frames;
    *PMM.lock() = Some(allocator);

    crate::serial_println!(
        "[PMM ] Bitmap allocator online: {} usable frames ({} free, CR3=0x{:012X}, NX={})",
        total_usable,
        initial_free,
        cr3_phys,
        nx_enabled
    );

    // Map 4 MiB kernel heap into higher-half virtual memory via our 4-level VMM.
    let heap_pages = HEAP_SIZE / PAGE_SIZE;
    let heap_flags = PageFlags::PRESENT | PageFlags::WRITABLE | PageFlags::NO_EXECUTE;

    for i in 0..heap_pages {
        let virt = HEAP_START + (i * PAGE_SIZE) as u64;
        let phys = match alloc_zeroed_frame() {
            Some(p) => p,
            None => {
                crate::serial_println!("[ERR ] Out of physical frames while mapping kernel heap.");
                return MemoryReport::default();
            }
        };
        if let Err(err) = map_page(virt, phys, heap_flags) {
            crate::serial_println!("[ERR ] Failed to map heap page {}: {:?}", i, err);
            return MemoryReport::default();
        }
    }

    // SAFETY: [HEAP_START, HEAP_START + HEAP_SIZE) was just mapped RW + NX with zeroed frames.
    unsafe {
        KERNEL_HEAP.lock().init(HEAP_START as *mut u8, HEAP_SIZE);
    }

    let heap_verified = verify_heap_and_vmm();
    let free_after = PMM.lock().as_ref().map(|p| p.free_frames).unwrap_or(0);

    MemoryReport {
        initialized: true,
        cr3_phys,
        total_frames: total_usable,
        free_frames: free_after,
        heap_start: HEAP_START,
        heap_size_kb: HEAP_SIZE / 1024,
        heap_verified,
    }
}
