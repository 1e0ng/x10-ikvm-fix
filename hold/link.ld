/* The bytes at the one address they are put at: right after the end of the code of 3.90's /lib/libipmi.so, in what fills
   its last page before its data (../src/library.rs, which checks both). erase_Symbol and console_log are that library's,
   by the entries it calls them through itself. */
ENTRY(enter)
erase_Symbol = 0x396e8;
console_log = 0x3907c;
SECTIONS
{
  . = 0x129980;
  .text : { KEEP(*(.text.enter)) *(.text .text.* .rodata .rodata.*) }
  .kept : { *(.data .data.* .bss .bss.* .got .got.* COMMON) }
  /DISCARD/ : { *(.ARM.exidx .ARM.exidx.* .ARM.extab .ARM.extab.* .ARM.attributes .comment .debug* .note* .dyn* .hash .gnu* .interp .rel*) }
  ASSERT(SIZEOF(.kept) == 0, "memory of its own, which it has nowhere to keep")
  ASSERT(. <= 0x12a000, "more than the page has room for")
}
