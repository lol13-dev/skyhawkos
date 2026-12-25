use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};

use super::gdt::{DOUBLE_FAULT_IST_INDEX, KERNEL_CS};
use super::{
    skyhawk_isr_64, skyhawk_isr_255, skyhawk_isr_stub_table, skyhawk_load_idt,
    skyhawk_read_cr2, skyhawk_trigger_int3,
    DescriptorTablePtr, InterruptFrame,
};

const IDT_ENTRIES: usize = 256;
const GATE_INTERRUPT_64: u8 = 0x8E; // Present=1, DPL=0, Type=0xE (64-bit Interrupt Gate)

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

const _: () = assert!(size_of::<IdtEntry>() == 16);

impl IdtEntry {
    const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    fn set_handler(&mut self, handler_addr: u64, ist_index: u8) {
        self.offset_low = (handler_addr & 0xFFFF) as u16;
        self.selector = KERNEL_CS;
        self.ist = ist_index & 0x07;
        self.type_attr = GATE_INTERRUPT_64;
        self.offset_mid = ((handler_addr >> 16) & 0xFFFF) as u16;
        self.offset_high = (handler_addr >> 32) as u32;
        self.reserved = 0;
    }
}

#[repr(C, align(16))]
struct IdtTable(UnsafeCell<[IdtEntry; IDT_ENTRIES]>);

// SAFETY: Mutated once during single-core early BSP init before interrupts are enabled.
unsafe impl Sync for IdtTable {}

static IDT: IdtTable = IdtTable(UnsafeCell::new([IdtEntry::missing(); IDT_ENTRIES]));
static BREAKPOINT_HITS: AtomicU64 = AtomicU64::new(0);

fn exception_name(vector: u64) -> &'static str {
    match vector {
        0 => "#DE Divide Error",
        1 => "#DB Debug",
        2 => "NMI Non-Maskable Interrupt",
        3 => "#BP Breakpoint",
        4 => "#OF Overflow",
        5 => "#BR Bound Range Exceeded",
        6 => "#UD Invalid Opcode",
        7 => "#NM Device Not Available",
        8 => "#DF Double Fault",
        10 => "#TS Invalid TSS",
        11 => "#NP Segment Not Present",
        12 => "#SS Stack-Segment Fault",
        13 => "#GP General Protection Fault",
        14 => "#PF Page Fault",
        16 => "#MF x87 Floating-Point",
        17 => "#AC Alignment Check",
        18 => "#MC Machine Check",
        19 => "#XM SIMD Floating-Point",
        20 => "#VE Virtualization Exception",
        21 => "#CP Control Protection",
        _ => "CPU Exception",
    }
}

pub fn init() {
    // SAFETY: Single-core BSP init; stubs are valid higher-half addresses from cpu_trampoline.cpp.
    unsafe {
        let table = &mut *IDT.0.get();
        for (vec, &stub_addr) in skyhawk_isr_stub_table.iter().enumerate() {
            let ist = if vec == 8 { DOUBLE_FAULT_IST_INDEX } else { 0 };
            table[vec].set_handler(stub_addr as u64, ist);
        }
        table[super::apic::LAPIC_TIMER_VECTOR as usize]
            .set_handler(skyhawk_isr_64 as *const () as usize as u64, 0);
        table[super::apic::LAPIC_SPURIOUS_VECTOR as usize]
            .set_handler(skyhawk_isr_255 as *const () as usize as u64, 0);

        let idtr = DescriptorTablePtr {
            limit: (size_of::<[IdtEntry; IDT_ENTRIES]>() - 1) as u16,
            base: IDT.0.get() as u64,
        };

        skyhawk_load_idt(&idtr);
    }

    crate::serial_println!(
        "[ARCH] 256-entry IDT loaded (50 vectors: 0..31 exceptions, 32..47 PIC IRQs, 64/255 LAPIC, #DF -> IST1)"
    );
}

/// Fires a real CPU `int3` instruction to verify the C++23 trampoline -> Rust dispatcher -> `iretq` loop.
pub fn run_self_test() -> bool {
    let before = BREAKPOINT_HITS.load(Ordering::SeqCst);
    // SAFETY: Vector 3 (#BP) is registered and returns cleanly via iretq.
    unsafe {
        skyhawk_trigger_int3();
    }
    let after = BREAKPOINT_HITS.load(Ordering::SeqCst);
    after == before + 1
}

#[no_mangle]
pub extern "C" fn skyhawk_exception_dispatch(frame: &InterruptFrame) {
    if frame.vector == super::apic::LAPIC_SPURIOUS_VECTOR as u64 {
        super::apic::on_spurious();
        return;
    }

    if frame.vector == super::apic::LAPIC_TIMER_VECTOR as u64 {
        super::apic::send_eoi();
        super::apic::on_timer_tick();
        super::sched::on_apic_timer_tick(frame);
        return;
    }

    // Hardware IRQs (Vectors 32..47 -> PIC IRQ0..IRQ15)
    if frame.vector >= 32 && frame.vector < 48 {
        let irq = (frame.vector - 32) as u8;
        if super::pic::is_spurious_irq(irq) {
            return;
        }
        match irq {
            0 => super::pic::on_timer_tick(),
            1 => crate::drivers::keyboard::on_irq(),
            12 => crate::drivers::mouse::on_irq(),
            _ => {}
        }
        super::pic::send_eoi(irq);
        return;
    }

    // Vector 3 (#BP): Non-fatal debug trap / boot self-test
    if frame.vector == 3 {
        let hits = BREAKPOINT_HITS.fetch_add(1, Ordering::SeqCst) + 1;
        crate::serial_println!(
            "[IDT ] #BP Breakpoint caught & recovered (hit #{}) at RIP=0x{:016X} RSP=0x{:016X}",
            hits,
            frame.rip,
            frame.rsp
        );
        return;
    }

    if (frame.cs & 3) == 3 {
        if frame.vector == 14 {
            // SAFETY: CR2 holds the faulting linear address on #PF.
            let cr2 = unsafe { skyhawk_read_cr2() };
            crate::serial_println!(
                "[RING3] Fault trapped & contained: vector 14 (#PF Page Fault) at RIP=0x{:016X} CR2=0x{:016X} ERR=0x{:X}",
                frame.rip,
                cr2,
                frame.error_code
            );
        } else {
            crate::serial_println!(
                "[RING3] Fault trapped & contained: vector {} ({}) at RIP=0x{:016X} ERR=0x{:X}",
                frame.vector,
                exception_name(frame.vector),
                frame.rip,
                frame.error_code
            );
        }
        unsafe {
            super::skyhawk_exit_ring3(super::syscall::RING3_FAULT_FLAG | frame.vector);
        }
    }

    crate::serial_println!("\n==================== CPU EXCEPTION ====================");
    crate::serial_println!(
        "  VECTOR : {} ({})",
        frame.vector,
        exception_name(frame.vector)
    );
    crate::serial_println!("  ERRCODE: 0x{:016X}", frame.error_code);
    crate::serial_println!(
        "  RIP    : 0x{:016X}   CS     : 0x{:04X}",
        frame.rip,
        frame.cs
    );
    crate::serial_println!(
        "  RSP    : 0x{:016X}   RFLAGS : 0x{:016X}",
        frame.rsp,
        frame.rflags
    );
    if frame.vector == 14 {
        // SAFETY: CR2 holds the faulting linear address on #PF.
        let cr2 = unsafe { skyhawk_read_cr2() };
        crate::serial_println!("  CR2    : 0x{:016X} (Page Fault Address)", cr2);
    }
    crate::serial_println!(
        "  RAX=0x{:016X} RBX=0x{:016X} RCX=0x{:016X}",
        frame.rax,
        frame.rbx,
        frame.rcx
    );
    crate::serial_println!(
        "  RDX=0x{:016X} RSI=0x{:016X} RDI=0x{:016X}",
        frame.rdx,
        frame.rsi,
        frame.rdi
    );
    crate::serial_println!("========================================================");

    x86_64::instructions::interrupts::disable();
    loop {
        x86_64::instructions::hlt();
    }
}