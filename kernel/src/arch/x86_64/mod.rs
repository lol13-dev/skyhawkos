pub mod gdt;
pub mod idt;
pub mod memory;
pub mod pic;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct DescriptorTablePtr {
    pub limit: u16,
    pub base: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

#[allow(dead_code)]
extern "C" {
    pub static skyhawk_isr_stub_table: [usize; 48];
    pub fn skyhawk_load_gdt(gdtr: *const DescriptorTablePtr, code_sel: u16, data_sel: u16);
    pub fn skyhawk_load_tss(tss_sel: u16);
    pub fn skyhawk_load_idt(idtr: *const DescriptorTablePtr);
    pub fn skyhawk_read_cr2() -> u64;
    pub fn skyhawk_read_cr3() -> u64;
    pub fn skyhawk_write_cr3(cr3_phys: u64);
    pub fn skyhawk_trigger_int3();
    pub fn skyhawk_rdmsr_raw(msr: u32) -> u64;
}

/// Initialize core x86_64 CPU tables (GDT + TSS/IST1 + 256-entry IDT) and run a
/// live `#BP` (`int3`) self-test to prove exception capture & `iretq` recovery.
pub fn init() -> bool {
    gdt::init();
    idt::init();
    idt::run_self_test()
}