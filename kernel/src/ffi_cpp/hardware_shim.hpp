#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// Return codes for C++23 hardware shim routines.
enum ShimStatus : int32_t {
    SHIM_OK                     =  0,
    SHIM_ERR_UNSUPPORTED_CPU    = -1,
    SHIM_ERR_HYPERVISOR_BLOCKED = -2,
    SHIM_ERR_MSR_LOCKED         = -3,
    SHIM_ERR_OUT_OF_RANGE       = -4,
    SHIM_ERR_MAILBOX_BUSY       = -5,
    SHIM_ERR_NULL_PTR           = -6,
};

/// Intel OC Mailbox (MSR 0x150) voltage plane identifiers.
enum VoltagePlane : uint8_t {
    PLANE_CPU_CORE     = 0,
    PLANE_INTEL_GPU    = 1,
    PLANE_CPU_CACHE    = 2,
    PLANE_SYSTEM_AGENT = 3,
    PLANE_ANALOG_IO    = 4,
};

/// Raw CPUID register output.
struct CpuidResult {
    uint32_t eax;
    uint32_t ebx;
    uint32_t ecx;
    uint32_t edx;
};

/// Decoded CPU vendor, topology, and power-management capability flags.
struct CpuIdentity {
    char     vendor[13];      // Null-terminated 12-char vendor string (e.g., "GenuineIntel")
    uint8_t  _pad0[3];
    uint32_t max_basic_leaf;
    uint32_t family;
    uint32_t model;
    uint32_t stepping;
    uint32_t base_mhz;        // CPUID leaf 0x16 base clock (0 if unavailable)
    uint32_t max_mhz;         // CPUID leaf 0x16 max turbo clock (0 if unavailable)
    uint8_t  is_intel;        // 1 if "GenuineIntel"
    uint8_t  has_msr;         // 1 if CPUID.01H:EDX[5]
    uint8_t  has_hwp;         // 1 if Intel Speed Shift (CPUID.06H:EAX[7])
    uint8_t  is_hypervisor;   // 1 if running inside a hypervisor/VM (CPUID.01H:ECX[31])
};

/// Decoded Intel RAPL package telemetry (pure integer milliwatts / raw counters).
struct RaplStatus {
    uint8_t  supported;         // 1 if bare-metal Intel RAPL MSRs were read
    uint8_t  locked;            // 1 if MSR 0x610 bit 63 LOCK is set
    uint8_t  pl1_enabled;       // MSR 0x610 bit 15
    uint8_t  pl1_clamped;       // MSR 0x610 bit 16
    uint8_t  pl2_enabled;       // MSR 0x610 bit 47
    uint8_t  pl2_clamped;       // MSR 0x610 bit 48
    uint8_t  power_unit_shift;  // MSR 0x606 bits [3:0]   -> 1 / 2^N Watts
    uint8_t  energy_unit_shift; // MSR 0x606 bits [12:8]  -> 1 / 2^N Joules
    uint32_t pl1_mw;            // Sustained Package Power Limit 1 (milliwatts)
    uint32_t pl2_mw;            // Short-term Burst Power Limit 2 (milliwatts)
    uint32_t tdp_mw;            // Thermal Design Power from MSR 0x614 (milliwatts)
    uint32_t energy_raw;        // Raw 32-bit wrapping energy counter from MSR 0x611
};

/// 10-byte GDTR / IDTR pointer structure for LGDT / LIDT.
struct __attribute__((packed)) DescriptorTablePtr {
    uint16_t limit;
    uint64_t base;
};

/// Register snapshot pushed by skyhawk_syscall_entry before calling Rust.
struct SyscallFrame {
    uint64_t rax;        // Syscall number (in) / return value (out)
    uint64_t rdi;        // Arg 1
    uint64_t rsi;        // Arg 2
    uint64_t rdx;        // Arg 3
    uint64_t r10;        // Arg 4
    uint64_t r8;         // Arg 5
    uint64_t r9;         // Arg 6
    uint64_t r15;
    uint64_t r14;
    uint64_t r13;
    uint64_t r12;
    uint64_t rbx;
    uint64_t rbp;
    uint64_t r11;        // Saved user RFLAGS
    uint64_t rcx;        // Saved user RIP
    uint64_t user_rsp;   // Saved user RSP
};

/// Full CPU register snapshot saved by skyhawk_isr_common before calling Rust.
struct InterruptFrame {
    uint64_t r15;
    uint64_t r14;
    uint64_t r13;
    uint64_t r12;
    uint64_t r11;
    uint64_t r10;
    uint64_t r9;
    uint64_t r8;
    uint64_t rbp;
    uint64_t rdi;
    uint64_t rsi;
    uint64_t rdx;
    uint64_t rcx;
    uint64_t rbx;
    uint64_t rax;
    uint64_t vector;
    uint64_t error_code;
    uint64_t rip;
    uint64_t cs;
    uint64_t rflags;
    uint64_t rsp;
    uint64_t ss;
};

// --- CPUID / MSR / VoltageShift / RAPL (msr_voltageshift.cpp) ---
void     skyhawk_cpuid(uint32_t leaf, uint32_t subleaf, CpuidResult* out);
int32_t  skyhawk_cpu_probe(CpuIdentity* out);
uint64_t skyhawk_rdmsr_raw(uint32_t msr);
void     skyhawk_wrmsr_raw(uint32_t msr, uint64_t value);
int32_t  skyhawk_rdmsr_safe(uint32_t msr, uint64_t* out_value);
int32_t  skyhawk_wrmsr_safe(uint32_t msr, uint64_t value);
int32_t  skyhawk_rapl_read(RaplStatus* out);
int32_t  skyhawk_rapl_clamp(uint32_t pl1_mw, uint32_t pl2_mw, uint8_t enable_clamp);
uint32_t skyhawk_rapl_delta_mw(
    uint32_t energy_start,
    uint32_t energy_end,
    uint32_t elapsed_ms,
    uint8_t  energy_unit_shift
);
int32_t  skyhawk_oc_read_voltage_mv(uint8_t plane, int16_t* out_mv);
int32_t  skyhawk_oc_set_voltage_mv(uint8_t plane, int16_t offset_mv);

// --- GDT / TSS / IDT / Control Registers & ISR Stubs (cpu_trampoline.cpp) ---
extern const uintptr_t skyhawk_isr_stub_table[48];
void     skyhawk_isr_64(void);
void     skyhawk_isr_255(void);

void     skyhawk_load_gdt(const DescriptorTablePtr* gdtr, uint16_t code_sel, uint16_t data_sel);
void     skyhawk_load_tss(uint16_t tss_sel);
void     skyhawk_load_idt(const DescriptorTablePtr* idtr);
uint64_t skyhawk_read_cr2(void);
uint64_t skyhawk_read_cr3(void);
void     skyhawk_write_cr3(uint64_t cr3_phys);
void     skyhawk_trigger_int3(void);

uint64_t skyhawk_read_cr0(void);
void     skyhawk_write_cr0(uint64_t val);
uint64_t skyhawk_read_cr4(void);
void     skyhawk_write_cr4(uint64_t val);
void     skyhawk_stac(void);
void     skyhawk_clac(void);

void     skyhawk_syscall_entry(void);
uint64_t skyhawk_run_ring3(uint64_t user_rip, uint64_t user_rsp, uint64_t kstack_top, uint64_t user_cr3);
[[noreturn]] void skyhawk_exit_ring3(uint64_t exit_code);
void     skyhawk_context_switch(
             uint64_t*   old_rsp_out,
             uint64_t    new_rsp,
             void*       old_fpu_out,
             const void* new_fpu_in
         );
void     skyhawk_task_trampoline(void);

void     skyhawk_fpu_init_hw(void);
void     skyhawk_fpu_save(void* area);
void     skyhawk_fpu_restore(const void* area);

/// Rust exception dispatcher invoked by skyhawk_isr_common.
void     skyhawk_exception_dispatch(const InterruptFrame* frame);

/// Rust SYSCALL dispatcher invoked by skyhawk_syscall_entry.
void     skyhawk_syscall_dispatch(SyscallFrame* frame);

#ifdef __cplusplus
}
#endif
