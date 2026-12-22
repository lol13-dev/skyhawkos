OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)

ENTRY(kmain)

PHDRS
{
    limine_requests PT_LOAD FLAGS((1 << 1) | (1 << 2)); /* RW */
    text            PT_LOAD FLAGS((1 << 0) | (1 << 2)); /* RX */
    rodata          PT_LOAD FLAGS((1 << 2));            /* R  */
    data            PT_LOAD FLAGS((1 << 1) | (1 << 2)); /* RW */
}

SECTIONS
{
    /* Higher-half kernel base (-2 GiB) required by -mcmodel=kernel */
    . = 0xffffffff80000000;

    .limine_requests : {
        KEEP(*(.requests_start_marker))
        KEEP(*(.requests))
        KEEP(*(.requests_end_marker))
    } :limine_requests

    /* Page-align next segment for strict W^X permissions */
    . = ALIGN(CONSTANT(MAXPAGESIZE));

    .text : {
        *(.text .text.*)
    } :text

    . = ALIGN(CONSTANT(MAXPAGESIZE));

    .rodata : {
        *(.rodata .rodata.*)
    } :rodata

    . = ALIGN(CONSTANT(MAXPAGESIZE));

    .data : {
        *(.data .data.*)
    } :data

    .bss : {
        *(.bss .bss.*)
        *(COMMON)
    } :data

    /DISCARD/ : {
        *(.eh_frame*)
        *(.note .note.*)
        *(.comment)
    }
}