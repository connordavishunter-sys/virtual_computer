OUTPUT_ARCH(riscv)
ENTRY(_start)
SECTIONS {
  /* where OpenSBI enters the next stage: the start of RAM plus 2 MiB */
  . = 0x80200000;
  .text : { *(.text.init) *(.text .text.*) }
  .rodata : { *(.rodata .rodata.*) }
  .data : { *(.data .data.*) *(.sdata .sdata.*) }
  .bss : { *(.bss .bss.*) *(.sbss .sbss.*) *(COMMON) }
}
