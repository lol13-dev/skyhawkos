pub mod acpi;
pub mod apic;
pub mod fpu;
pub mod gdt;
pub mod idt;
pub mod memory;
pub mod pic;
pub mod sched;
pub mod security;
pub mod syscall;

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

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CpuidResult {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SyscallFrame {
    pub rax: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub r11: u64,
    pub rcx: u64,
    pub user_rsp: u64,
}

#[allow(dead_code)]
extern "C" {
    pub static skyhawk_isr_stub_table: [usize; 48];
    pub fn skyhawk_isr_64();
    pub fn skyhawk_isr_255();
    pub fn skyhawk_load_gdt(gdtr: *const DescriptorTablePtr, code_sel: u16, data_sel: u16);
    pub fn skyhawk_load_tss(tss_sel: u16);
    pub fn skyhawk_load_idt(idtr: *const DescriptorTablePtr);
    pub fn skyhawk_read_cr2() -> u64;
    pub fn skyhawk_read_cr3() -> u64;
    pub fn skyhawk_write_cr3(cr3_phys: u64);
    pub fn skyhawk_trigger_int3();
    pub fn skyhawk_rdmsr_raw(msr: u32) -> u64;
    pub fn skyhawk_cpuid(leaf: u32, subleaf: u32, out: *mut CpuidResult);
    pub fn skyhawk_wrmsr_raw(msr: u32, value: u64);
    pub fn skyhawk_read_cr0() -> u64;
    pub fn skyhawk_write_cr0(val: u64);
    pub fn skyhawk_read_cr4() -> u64;
    pub fn skyhawk_write_cr4(val: u64);
    pub fn skyhawk_stac();
    pub fn skyhawk_clac();
    pub fn skyhawk_syscall_entry();
    pub fn skyhawk_run_ring3(user_rip: u64, user_rsp: u64, kstack_top: u64, user_cr3: u64) -> u64;
    pub fn skyhawk_exit_ring3(exit_code: u64) -> !;
    pub fn skyhawk_context_switch(
        old_rsp_out: *mut u64,
        new_rsp: u64,
        old_fpu_out: *mut u8,
        new_fpu_in: *const u8,
    );
    pub fn skyhawk_task_trampoline();
    pub fn skyhawk_fpu_init_hw();
    pub fn skyhawk_fpu_save(area: *mut u8);
    pub fn skyhawk_fpu_restore(area: *const u8);
}

/// Initialize core x86_64 CPU tables (GDT + TSS/IST1 + 256-entry IDT) and run a
/// live `#BP` (`int3`) self-test to prove exception capture & `iretq` recovery.
pub fn init() -> (bool, security::SecurityStatus) {
    gdt::init();
    idt::init();
    let idt_ok = idt::run_self_test();
    let sec = security::init();
    let _ = fpu::init();
    syscall::init();
    (idt_ok, sec)
}
