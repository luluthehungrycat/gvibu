/* VIBIX flat binary linker script
 *
 * Programs load at 0x2000000 (physical flat address space).
 * The kernel maps one 4 KiB stack page right after the image; _start moves
 * to a larger stack taken from brk (see main.rs).
 *
 * Usage:
 *   cargo rustc --target x86_64-unknown-none --release -- \
 *     -C link-arg=-Tvibix.ld -C link-arg=-nostartfiles
 *   objcopy -O binary target/.../vibix vibix.bin
 */

OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)

SECTIONS
{
    . = 0x2000000;

    .text : ALIGN(16) {
        KEEP(*(.text._start))
        *(.text .text.*)
    }

    .rodata : ALIGN(16) {
        *(.rodata .rodata.*)
    }

    /* .bss is placed inside .data so that `objcopy -O binary` writes its
     * zero bytes into the file. The kernel maps exactly the file's pages and
     * knows nothing of a separate zero-fill size; a NOBITS .bss past the end
     * of the file would share the page the kernel maps as the initial stack. */
    .data : ALIGN(16) {
        *(.data .data.*)
        . = ALIGN(16);
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    }

    /* Strip unnecessary ELF sections — they waste space in the flat binary */
    /DISCARD/ : {
        *(.comment)
        *(.note.*)
        *(.eh_frame)
        *(.eh_frame_hdr)
        *(.debug*)
    }
}
