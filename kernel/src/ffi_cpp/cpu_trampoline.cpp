#include "hardware_shim.hpp"

asm(
    ".section .text\n"
    ".macro SKYHAWK_ISR_NOERR vec\n"
    ".global skyhawk_isr_\\vec\n"
    "skyhawk_isr_\\vec:\n"
    "    pushq $0\n"
    "    pushq $\\vec\n"
    "    jmp skyhawk_isr_common\n"
    ".endm\n"
    "\n"
    ".macro SKYHAWK_ISR_ERR vec\n"
    ".global skyhawk_isr_\\vec\n"
    "skyhawk_isr_\\vec:\n"
    "    pushq $\\vec\n"
    "    jmp skyhawk_isr_common\n"
    ".endm\n"
    "\n"
    "SKYHAWK_ISR_NOERR 0\n"
    "SKYHAWK_ISR_NOERR 1\n"
    "SKYHAWK_ISR_NOERR 2\n"
    "SKYHAWK_ISR_NOERR 3\n"
    "SKYHAWK_ISR_NOERR 4\n"
    "SKYHAWK_ISR_NOERR 5\n"
    "SKYHAWK_ISR_NOERR 6\n"
    "SKYHAWK_ISR_NOERR 7\n"
    "SKYHAWK_ISR_ERR   8\n"
    "SKYHAWK_ISR_NOERR 9\n"
    "SKYHAWK_ISR_ERR   10\n"
    "SKYHAWK_ISR_ERR   11\n"
    "SKYHAWK_ISR_ERR   12\n"
    "SKYHAWK_ISR_ERR   13\n"
    "SKYHAWK_ISR_ERR   14\n"
    "SKYHAWK_ISR_NOERR 15\n"
    "SKYHAWK_ISR_NOERR 16\n"
    "SKYHAWK_ISR_ERR   17\n"
    "SKYHAWK_ISR_NOERR 18\n"
    "SKYHAWK_ISR_NOERR 19\n"
    "SKYHAWK_ISR_NOERR 20\n"
    "SKYHAWK_ISR_ERR   21\n"
    "SKYHAWK_ISR_NOERR 22\n"
    "SKYHAWK_ISR_NOERR 23\n"
    "SKYHAWK_ISR_NOERR 24\n"
    "SKYHAWK_ISR_NOERR 25\n"
    "SKYHAWK_ISR_NOERR 26\n"
    "SKYHAWK_ISR_NOERR 27\n"
    "SKYHAWK_ISR_NOERR 28\n"
    "SKYHAWK_ISR_ERR   29\n"
    "SKYHAWK_ISR_ERR   30\n"
    "SKYHAWK_ISR_NOERR 31\n"
    "\n"
    "SKYHAWK_ISR_NOERR 32\n"
    "SKYHAWK_ISR_NOERR 33\n"
    "SKYHAWK_ISR_NOERR 34\n"
    "SKYHAWK_ISR_NOERR 35\n"
    "SKYHAWK_ISR_NOERR 36\n"
    "SKYHAWK_ISR_NOERR 37\n"
    "SKYHAWK_ISR_NOERR 38\n"
    "SKYHAWK_ISR_NOERR 39\n"
    "SKYHAWK_ISR_NOERR 40\n"
    "SKYHAWK_ISR_NOERR 41\n"
    "SKYHAWK_ISR_NOERR 42\n"
    "SKYHAWK_ISR_NOERR 43\n"
    "SKYHAWK_ISR_NOERR 44\n"
    "SKYHAWK_ISR_NOERR 45\n"
    "SKYHAWK_ISR_NOERR 46\n"
    "SKYHAWK_ISR_NOERR 47\n"
    "SKYHAWK_ISR_NOERR 64\n"
    "SKYHAWK_ISR_NOERR 255\n"
    "\n"
    ".balign 16\n"
    ".global skyhawk_isr_common\n"
    "skyhawk_isr_common:\n"
    "    pushq %rax\n"
    "    pushq %rbx\n"
    "    pushq %rcx\n"
    "    pushq %rdx\n"
    "    pushq %rsi\n"
    "    pushq %rdi\n"
    "    pushq %rbp\n"
    "    pushq %r8\n"
    "    pushq %r9\n"
    "    pushq %r10\n"
    "    pushq %r11\n"
    "    pushq %r12\n"
    "    pushq %r13\n"
    "    pushq %r14\n"
    "    pushq %r15\n"
    "    cld\n"
    "    movq %rsp, %rdi\n"
    "    call skyhawk_exception_dispatch\n"
    "    popq %r15\n"
    "    popq %r14\n"
    "    popq %r13\n"
    "    popq %r12\n"
    "    popq %r11\n"
    "    popq %r10\n"
    "    popq %r9\n"
    "    popq %r8\n"
    "    popq %rbp\n"
    "    popq %rdi\n"
    "    popq %rsi\n"
    "    popq %rdx\n"
    "    popq %rcx\n"
    "    popq %rbx\n"
    "    popq %rax\n"
    "    addq $16, %rsp\n"
    "    iretq\n"
    "\n"
    ".section .rodata\n"
    ".balign 8\n"
    ".global skyhawk_isr_stub_table\n"
    "skyhawk_isr_stub_table:\n"
    "    .quad skyhawk_isr_0\n"
    "    .quad skyhawk_isr_1\n"
    "    .quad skyhawk_isr_2\n"
    "    .quad skyhawk_isr_3\n"
    "    .quad skyhawk_isr_4\n"
    "    .quad skyhawk_isr_5\n"
    "    .quad skyhawk_isr_6\n"
    "    .quad skyhawk_isr_7\n"
    "    .quad skyhawk_isr_8\n"
    "    .quad skyhawk_isr_9\n"
    "    .quad skyhawk_isr_10\n"
    "    .quad skyhawk_isr_11\n"
    "    .quad skyhawk_isr_12\n"
    "    .quad skyhawk_isr_13\n"
    "    .quad skyhawk_isr_14\n"
    "    .quad skyhawk_isr_15\n"
    "    .quad skyhawk_isr_16\n"
    "    .quad skyhawk_isr_17\n"
    "    .quad skyhawk_isr_18\n"
    "    .quad skyhawk_isr_19\n"
    "    .quad skyhawk_isr_20\n"
    "    .quad skyhawk_isr_21\n"
    "    .quad skyhawk_isr_22\n"
    "    .quad skyhawk_isr_23\n"
    "    .quad skyhawk_isr_24\n"
    "    .quad skyhawk_isr_25\n"
    "    .quad skyhawk_isr_26\n"
    "    .quad skyhawk_isr_27\n"
    "    .quad skyhawk_isr_28\n"
    "    .quad skyhawk_isr_29\n"
    "    .quad skyhawk_isr_30\n"
    "    .quad skyhawk_isr_31\n"
    "    .quad skyhawk_isr_32\n"
    "    .quad skyhawk_isr_33\n"
    "    .quad skyhawk_isr_34\n"
    "    .quad skyhawk_isr_35\n"
    "    .quad skyhawk_isr_36\n"
    "    .quad skyhawk_isr_37\n"
    "    .quad skyhawk_isr_38\n"
    "    .quad skyhawk_isr_39\n"
    "    .quad skyhawk_isr_40\n"
    "    .quad skyhawk_isr_41\n"
    "    .quad skyhawk_isr_42\n"
    "    .quad skyhawk_isr_43\n"
    "    .quad skyhawk_isr_44\n"
    "    .quad skyhawk_isr_45\n"
    "    .quad skyhawk_isr_46\n"
    "    .quad skyhawk_isr_47\n"
    ".section .text\n"
);

asm(
    ".section .bss\n"
    ".balign 8\n"
    "g_syscall_kstack:   .quad 0\n"
    "g_user_saved_rsp:   .quad 0\n"
    "g_ring3_return_rsp: .quad 0\n"
    "g_ring3_return_cr3: .quad 0\n"
    ".global g_fpu_ready\n"
    "g_fpu_ready:        .quad 0\n"
    ".balign 16\n"
    ".global g_clean_fxsave\n"
    "g_clean_fxsave:     .skip 512\n"
    "\n"
    ".section .text\n"
    ".balign 16\n"
    ".global skyhawk_syscall_entry\n"
    "skyhawk_syscall_entry:\n"
    "    movq %rsp, g_user_saved_rsp(%rip)\n"
    "    movq g_syscall_kstack(%rip), %rsp\n"
    "    pushq g_user_saved_rsp(%rip)\n"
    "    pushq %rcx\n"
    "    pushq %r11\n"
    "    pushq %rbp\n"
    "    pushq %rbx\n"
    "    pushq %r12\n"
    "    pushq %r13\n"
    "    pushq %r14\n"
    "    pushq %r15\n"
    "    pushq %r9\n"
    "    pushq %r8\n"
    "    pushq %r10\n"
    "    pushq %rdx\n"
    "    pushq %rsi\n"
    "    pushq %rdi\n"
    "    pushq %rax\n"
    "    cld\n"
    "    movq %rsp, %rdi\n"
    "    call skyhawk_syscall_dispatch\n"
    "    popq %rax\n"
    "    popq %rdi\n"
    "    popq %rsi\n"
    "    popq %rdx\n"
    "    popq %r10\n"
    "    popq %r8\n"
    "    popq %r9\n"
    "    popq %r15\n"
    "    popq %r14\n"
    "    popq %r13\n"
    "    popq %r12\n"
    "    popq %rbx\n"
    "    popq %rbp\n"
    "    popq %r11\n"
    "    popq %rcx\n"
    "    popq %rsp\n"
    "    sysretq\n"
    "\n"
    ".balign 16\n"
    ".global skyhawk_run_ring3\n"
    "skyhawk_run_ring3:\n"
    "    pushq %rbx\n"
    "    pushq %rbp\n"
    "    pushq %r12\n"
    "    pushq %r13\n"
    "    pushq %r14\n"
    "    pushq %r15\n"
    "    pushfq\n"
    "    cli\n"
    "    cmpq $0, g_fpu_ready(%rip)\n"
    "    je 1f\n"
    "    fxrstor64 g_clean_fxsave(%rip)\n"
    "1:\n"
    "    movq %rsp, g_ring3_return_rsp(%rip)\n"
    "    movq %rdx, g_syscall_kstack(%rip)\n"
    "    movq %cr3, %rax\n"
    "    movq %rax, g_ring3_return_cr3(%rip)\n"
    "    movq %rcx, %cr3\n"
    "    pushq $0x1B\n"
    "    pushq %rsi\n"
    "    pushq $0x202\n"
    "    pushq $0x23\n"
    "    pushq %rdi\n"
    "    movw $0x1B, %ax\n"
    "    movw %ax, %ds\n"
    "    movw %ax, %es\n"
    "    xorq %rax, %rax\n"
    "    xorq %rbx, %rbx\n"
    "    xorq %rcx, %rcx\n"
    "    xorq %rdx, %rdx\n"
    "    xorq %rsi, %rsi\n"
    "    xorq %rdi, %rdi\n"
    "    xorq %rbp, %rbp\n"
    "    xorq %r8, %r8\n"
    "    xorq %r9, %r9\n"
    "    xorq %r10, %r10\n"
    "    xorq %r11, %r11\n"
    "    xorq %r12, %r12\n"
    "    xorq %r13, %r13\n"
    "    xorq %r14, %r14\n"
    "    xorq %r15, %r15\n"
    "    iretq\n"
    "\n"
    ".balign 16\n"
    ".global skyhawk_exit_ring3\n"
    "skyhawk_exit_ring3:\n"
    "    cli\n"
    "    movq %rdi, %rax\n"
    "    movw $0x10, %dx\n"
    "    movw %dx, %ds\n"
    "    movw %dx, %es\n"
    "    movq g_ring3_return_cr3(%rip), %rdx\n"
    "    movq %rdx, %cr3\n"
    "    movq g_ring3_return_rsp(%rip), %rsp\n"
    "    popfq\n"
    "    popq %r15\n"
    "    popq %r14\n"
    "    popq %r13\n"
    "    popq %r12\n"
    "    popq %rbp\n"
    "    popq %rbx\n"
    "    ret\n"
    "\n"
    ".balign 16\n"
    ".global skyhawk_context_switch\n"
    "skyhawk_context_switch:\n"
    "    pushfq\n"
    "    pushq %rbx\n"
    "    pushq %rbp\n"
    "    pushq %r12\n"
    "    pushq %r13\n"
    "    pushq %r14\n"
    "    pushq %r15\n"
    "    testq %rdx, %rdx\n"
    "    jz 1f\n"
    "    fxsave64 (%rdx)\n"
    "1:\n"
    "    movq %rsp, (%rdi)\n"
    "    movq %rsi, %rsp\n"
    "    testq %rcx, %rcx\n"
    "    jz 2f\n"
    "    fxrstor64 (%rcx)\n"
    "2:\n"
    "    popq %r15\n"
    "    popq %r14\n"
    "    popq %r13\n"
    "    popq %r12\n"
    "    popq %rbp\n"
    "    popq %rbx\n"
    "    popfq\n"
    "    retq\n"
    "\n"
    ".balign 16\n"
    ".global skyhawk_task_trampoline\n"
    "skyhawk_task_trampoline:\n"
    "    movq %r13, %rdi\n"
    "    sti\n"
    "    callq *%r12\n"
    "1:\n"
    "    hlt\n"
    "    jmp 1b\n"
);

extern "C" {

void skyhawk_load_gdt(const DescriptorTablePtr* gdtr, uint16_t code_sel, uint16_t data_sel) {
    if (gdtr == nullptr) {
        return;
    }

    const uint64_t code_sel_64 = static_cast<uint64_t>(code_sel);
    asm volatile(
        "lgdt (%[gdtr])\n\t"
        "movw %[dsel], %%ds\n\t"
        "movw %[dsel], %%es\n\t"
        "movw %[dsel], %%fs\n\t"
        "movw %[dsel], %%gs\n\t"
        "movw %[dsel], %%ss\n\t"
        "pushq %[csel]\n\t"
        "leaq 1f(%%rip), %%rax\n\t"
        "pushq %%rax\n\t"
        "lretq\n\t"
        "1:\n\t"
        :
        : [gdtr] "r"(gdtr),
          [csel] "r"(code_sel_64),
          [dsel] "r"(data_sel)
        : "rax", "memory"
    );
}

void skyhawk_load_tss(uint16_t tss_sel) {
    asm volatile("ltr %0" : : "r"(tss_sel) : "memory");
}

void skyhawk_load_idt(const DescriptorTablePtr* idtr) {
    if (idtr == nullptr) {
        return;
    }
    asm volatile("lidt (%0)" : : "r"(idtr) : "memory");
}

uint64_t skyhawk_read_cr2(void) {
    uint64_t value = 0ULL;
    asm volatile("movq %%cr2, %0" : "=r"(value));
    return value;
}

uint64_t skyhawk_read_cr3(void) {
    uint64_t value = 0ULL;
    asm volatile("movq %%cr3, %0" : "=r"(value));
    return value;
}

void skyhawk_write_cr3(uint64_t cr3_phys) {
    asm volatile("movq %0, %%cr3" : : "r"(cr3_phys) : "memory");
}

void skyhawk_trigger_int3(void) {
    asm volatile("int3" ::: "memory");
}

uint64_t skyhawk_read_cr0(void) {
    uint64_t val = 0ULL;
    asm volatile("movq %%cr0, %0" : "=r"(val));
    return val;
}

void skyhawk_write_cr0(uint64_t val) {
    asm volatile("movq %0, %%cr0" : : "r"(val) : "memory");
}

uint64_t skyhawk_read_cr4(void) {
    uint64_t val = 0ULL;
    asm volatile("movq %%cr4, %0" : "=r"(val));
    return val;
}

void skyhawk_write_cr4(uint64_t val) {
    asm volatile("movq %0, %%cr4" : : "r"(val) : "memory");
}

void skyhawk_stac(void) {
    asm volatile(".byte 0x0f, 0x01, 0xcb" ::: "cc", "memory");
}

void skyhawk_clac(void) {
    asm volatile(".byte 0x0f, 0x01, 0xca" ::: "cc", "memory");
}

extern uint8_t g_clean_fxsave[512];
extern uint64_t g_fpu_ready;

void skyhawk_fpu_init_hw(void) {
    for (size_t i = 0; i < 512U; ++i) {
        g_clean_fxsave[i] = 0U;
    }
    g_clean_fxsave[0] = 0x7FU;
    g_clean_fxsave[1] = 0x03U;
    g_clean_fxsave[24] = 0x80U;
    g_clean_fxsave[25] = 0x1FU;

    asm volatile(
        "fninit\n\t"
        "fxrstor64 (%0)\n\t"
        "fxsave64 (%0)\n\t"
        :
        : "r"(g_clean_fxsave)
        : "memory"
    );
    g_fpu_ready = 1ULL;
}

void skyhawk_fpu_save(void* area) {
    if (area == nullptr) {
        return;
    }
    asm volatile("fxsave64 (%0)" : : "r"(area) : "memory");
}

void skyhawk_fpu_restore(const void* area) {
    if (area == nullptr) {
        return;
    }
    asm volatile("fxrstor64 (%0)" : : "r"(area) : "memory");
}

} // extern "C"
