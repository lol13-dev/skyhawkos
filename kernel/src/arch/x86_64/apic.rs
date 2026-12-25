use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

use super::memory::{map_page, PageFlags};
use super::pic;
use super::{skyhawk_cpuid, skyhawk_rdmsr_raw, skyhawk_wrmsr_raw, CpuidResult};

pub const LAPIC_MMIO_VA: u64 = 0xFFFF_9800_0000_0000;
pub const LAPIC_TIMER_VECTOR: u8 = 64;
pub const LAPIC_SPURIOUS_VECTOR: u8 = 255;
pub const LAPIC_HZ: u64 = 100;

const MSR_IA32_APIC_BASE: u32 = 0x1B;
const APIC_BASE_X2APIC: u64 = 1 << 10;
const APIC_BASE_ENABLE: u64 = 1 << 11;
const APIC_PHYS_MASK: u64 = 0x000F_FFFF_FFFF_F000;

const REG_ID: usize = 0x020;
const REG_VERSION: usize = 0x030;
const REG_TPR: usize = 0x080;
const REG_EOI: usize = 0x0B0;
const REG_SVR: usize = 0x0F0;
const REG_LVT_TIMER: usize = 0x320;
const REG_TIMER_INIT_CNT: usize = 0x380;
const REG_TIMER_CURR_CNT: usize = 0x390;
const REG_TIMER_DIV: usize = 0x3E0;

const SVR_SW_ENABLE: u32 = 1 << 8;
const LVT_MASKED: u32 = 1 << 16;
const LVT_PERIODIC: u32 = 1 << 17;
const TIMER_DIV_16: u32 = 0x3;

#[derive(Clone, Copy, Default)]
pub struct ApicStatus {
    pub present: bool,
    pub enabled: bool,
    pub apic_id: u8,
    pub version: u8,
    pub phys_base: u64,
    pub ticks_per_10ms: u32,
}

static APIC_ENABLED: AtomicBool = AtomicBool::new(false);
static APIC_TICKS: AtomicU64 = AtomicU64::new(0);
static APIC_SPURIOUS: AtomicU64 = AtomicU64::new(0);
static APIC_STATUS: Mutex<ApicStatus> = Mutex::new(ApicStatus {
    present: false,
    enabled: false,
    apic_id: 0,
    version: 0,
    phys_base: 0,
    ticks_per_10ms: 0,
});

#[inline]
unsafe fn read_reg(offset: usize) -> u32 {
    read_volatile((LAPIC_MMIO_VA as usize + offset) as *const u32)
}

#[inline]
unsafe fn write_reg(offset: usize, val: u32) {
    write_volatile((LAPIC_MMIO_VA as usize + offset) as *mut u32, val);
}

#[inline]
pub fn is_enabled() -> bool {
    APIC_ENABLED.load(Ordering::Acquire)
}

pub fn status() -> ApicStatus {
    *APIC_STATUS.lock()
}

#[inline]
pub fn send_eoi() {
    if APIC_ENABLED.load(Ordering::Relaxed) {
        unsafe {
            write_reg(REG_EOI, 0);
        }
    }
}

#[inline]
pub fn on_timer_tick() {
    APIC_TICKS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn on_spurious() {
    APIC_SPURIOUS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn ticks() -> u64 {
    APIC_TICKS.load(Ordering::Relaxed)
}

#[inline]
pub fn spurious_count() -> u64 {
    APIC_SPURIOUS.load(Ordering::Relaxed)
}

pub fn init() -> ApicStatus {
    let mut leaf1 = CpuidResult::default();
    unsafe {
        skyhawk_cpuid(1, 0, &mut leaf1);
    }

    let has_msr = (leaf1.edx & (1 << 5)) != 0;
    let has_apic = (leaf1.edx & (1 << 9)) != 0;
    if !(has_msr && has_apic) {
        crate::serial_println!("[APIC] Local APIC unavailable on this CPU; staying on PIT only.");
        return ApicStatus::default();
    }

    let mut base_msr = unsafe { skyhawk_rdmsr_raw(MSR_IA32_APIC_BASE) };
    if (base_msr & APIC_BASE_X2APIC) != 0 {
        crate::serial_println!("[APIC] Firmware left x2APIC active; MMIO xAPIC skipped.");
        return ApicStatus {
            present: true,
            ..ApicStatus::default()
        };
    }

    if (base_msr & APIC_BASE_ENABLE) == 0 {
        base_msr |= APIC_BASE_ENABLE;
        unsafe {
            skyhawk_wrmsr_raw(MSR_IA32_APIC_BASE, base_msr);
        }
    }

    let phys_base = base_msr & APIC_PHYS_MASK;
    let mmio_flags = PageFlags::PRESENT
        | PageFlags::WRITABLE
        | PageFlags::WRITE_THROUGH
        | PageFlags::NO_CACHE
        | PageFlags::NO_EXECUTE;

    if let Err(err) = map_page(LAPIC_MMIO_VA, phys_base, mmio_flags) {
        crate::serial_println!("[APIC] Failed to map MMIO 0x{:08X}: {:?}", phys_base, err);
        return ApicStatus {
            present: true,
            phys_base,
            ..ApicStatus::default()
        };
    }

    let (apic_id, version, ticks_per_10ms) = unsafe {
        let id = ((read_reg(REG_ID) >> 24) & 0xFF) as u8;
        let ver = (read_reg(REG_VERSION) & 0xFF) as u8;

        write_reg(REG_TPR, 0);
        write_reg(REG_SVR, SVR_SW_ENABLE | (LAPIC_SPURIOUS_VECTOR as u32));
        write_reg(REG_TIMER_DIV, TIMER_DIV_16);
        write_reg(REG_LVT_TIMER, LVT_MASKED | (LAPIC_TIMER_VECTOR as u32));
        write_reg(REG_TIMER_INIT_CNT, 0);

        // Briefly enable IRQs so 100 Hz PIT (IRQ0) clocks a clean 50 ms calibration window,
        // with a bounded timeout so machines without legacy 8259 IRQ0 never hang at boot.
        let was_enabled = x86_64::instructions::interrupts::are_enabled();
        x86_64::instructions::interrupts::enable();

        let edge = pic::ticks();
        let mut pit_alive = false;
        for _ in 0..20_000_000u32 {
            if pic::ticks() != edge {
                pit_alive = true;
                break;
            }
            core::hint::spin_loop();
        }

        let per_10ms = if pit_alive {
            let start_pit = pic::ticks();
            write_reg(REG_TIMER_INIT_CNT, u32::MAX);

            const CALIBRATION_PIT_TICKS: u64 = 5; // 50 ms at 100 Hz
            let mut spins = 0u32;
            while pic::ticks() < start_pit + CALIBRATION_PIT_TICKS && spins < 80_000_000 {
                spins += 1;
                core::hint::spin_loop();
            }

            let remaining = read_reg(REG_TIMER_CURR_CNT);
            write_reg(REG_TIMER_INIT_CNT, 0);

            let pit_delta = pic::ticks().saturating_sub(start_pit).max(1) as u32;
            let elapsed = u32::MAX.saturating_sub(remaining);
            (elapsed / pit_delta).max(1_000)
        } else {
            write_reg(REG_TIMER_INIT_CNT, 0);
            crate::serial_println!(
                "[APIC] Legacy PIT IRQ0 inactive -- using fallback 100Hz bus divisor (500000)"
            );
            500_000u32
        };

        if !was_enabled {
            x86_64::instructions::interrupts::disable();
        }

        write_reg(REG_TIMER_DIV, TIMER_DIV_16);
        write_reg(REG_LVT_TIMER, LVT_PERIODIC | (LAPIC_TIMER_VECTOR as u32));
        write_reg(REG_TIMER_INIT_CNT, per_10ms);

        (id, ver, per_10ms)
    };

    let st = ApicStatus {
        present: true,
        enabled: true,
        apic_id,
        version,
        phys_base,
        ticks_per_10ms,
    };
    *APIC_STATUS.lock() = st;
    APIC_ENABLED.store(true, Ordering::Release);

    crate::serial_println!(
        "[APIC] Local APIC online: ID={} ver=0x{:02X} MMIO=0x{:08X} -> 0x{:016X} | Timer {}Hz ({} bus ticks/10ms, vec={})",
        apic_id,
        version,
        phys_base,
        LAPIC_MMIO_VA,
        LAPIC_HZ,
        ticks_per_10ms,
        LAPIC_TIMER_VECTOR
    );

    st
}
