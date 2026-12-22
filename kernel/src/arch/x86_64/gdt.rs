use core::cell::UnsafeCell;
use core::mem::size_of;

use super::{skyhawk_load_gdt, skyhawk_load_tss, DescriptorTablePtr};

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
#[allow(dead_code)]
pub const USER_DS: u16 = 0x18 | 3;
#[allow(dead_code)]
pub const USER_CS: u16 = 0x20 | 3;
pub const TSS_SEL: u16 = 0x28;

pub const DOUBLE_FAULT_IST_INDEX: u8 = 1;
const DOUBLE_FAULT_STACK_SIZE: usize = 16 * 1024;
const RING0_STACK_SIZE: usize = 16 * 1024;

#[repr(C, packed)]
struct TaskStateSegment {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

const _: () = assert!(size_of::<TaskStateSegment>() == 104);

impl TaskStateSegment {
    const fn new() -> Self {
        Self {
            reserved0: 0,
            rsp: [0; 3],
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iomap_base: size_of::<Self>() as u16,
        }
    }
}

#[repr(C, align(16))]
struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: Mutated once during single-core early BSP boot before interrupts are enabled.
unsafe impl<T> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    const fn new(val: T) -> Self {
        Self(UnsafeCell::new(val))
    }

    fn get(&self) -> *mut T {
        self.0.get()
    }
}

static DOUBLE_FAULT_STACK: SyncCell<[u8; DOUBLE_FAULT_STACK_SIZE]> =
    SyncCell::new([0; DOUBLE_FAULT_STACK_SIZE]);
static RING0_STACK: SyncCell<[u8; RING0_STACK_SIZE]> =
    SyncCell::new([0; RING0_STACK_SIZE]);
static TSS: SyncCell<TaskStateSegment> = SyncCell::new(TaskStateSegment::new());
static GDT: SyncCell<[u64; 7]> = SyncCell::new([0; 7]);

fn encode_tss_descriptor(base: u64, limit: u32) -> (u64, u64) {
    let lim_lo = (limit as u64) & 0xFFFF;
    let lim_hi = ((limit as u64) >> 16) & 0x0F;
    let base_lo = base & 0x00FF_FFFF;
    let base_mid = (base >> 24) & 0xFF;
    let base_hi = (base >> 32) & 0xFFFF_FFFF;

    // Type = 0x9 (Available 64-bit TSS), S = 0, DPL = 0, P = 1 -> 0x89
    let low = lim_lo | (base_lo << 16) | (0x89u64 << 40) | (lim_hi << 48) | (base_mid << 56);
    let high = base_hi;
    (low, high)
}

pub fn init() {
    // SAFETY: Single-core BSP init before interrupts are enabled.
    unsafe {
        let df_stack_top =
            (DOUBLE_FAULT_STACK.get() as u64).wrapping_add(DOUBLE_FAULT_STACK_SIZE as u64);

        let tss = &mut *TSS.get();
        tss.ist[(DOUBLE_FAULT_IST_INDEX - 1) as usize] = df_stack_top;
        let r0_stack_top =
            (RING0_STACK.get() as u64).wrapping_add(RING0_STACK_SIZE as u64);
        tss.rsp[0] = r0_stack_top;

        let tss_base = TSS.get() as u64;
        let tss_limit = (size_of::<TaskStateSegment>() - 1) as u32;
        let (tss_lo, tss_hi) = encode_tss_descriptor(tss_base, tss_limit);

        let gdt = &mut *GDT.get();
        gdt[0] = 0x0000_0000_0000_0000; // 0x00: Null descriptor
        gdt[1] = 0x00AF_9A00_0000_FFFF; // 0x08: Kernel Code (64-bit, RX, DPL 0)
        gdt[2] = 0x00CF_9200_0000_FFFF; // 0x10: Kernel Data (RW, DPL 0)
        gdt[3] = 0x00CF_F200_0000_FFFF; // 0x18: User Data   (RW, DPL 3)
        gdt[4] = 0x00AF_FA00_0000_FFFF; // 0x20: User Code   (64-bit, RX, DPL 3)
        gdt[5] = tss_lo;                // 0x28: 64-bit TSS  (low 8 bytes)
        gdt[6] = tss_hi;                // 0x30: 64-bit TSS  (high 8 bytes)

        let gdtr = DescriptorTablePtr {
            limit: (size_of::<[u64; 7]>() - 1) as u16,
            base: GDT.get() as u64,
        };

        skyhawk_load_gdt(&gdtr, KERNEL_CS, KERNEL_DS);
        skyhawk_load_tss(TSS_SEL);
    }

    crate::serial_println!(
        "[ARCH] GDT + 64-bit TSS online (CS=0x{:02X} DS=0x{:02X} TSS=0x{:02X} IST1=16KiB)",
        KERNEL_CS,
        KERNEL_DS,
        TSS_SEL
    );
}

/// Returns the 16-byte-aligned top of the dedicated Ring-0 interrupt/syscall stack.
pub fn ring0_stack_top() -> u64 {
    (RING0_STACK.get() as u64).wrapping_add(RING0_STACK_SIZE as u64)
}