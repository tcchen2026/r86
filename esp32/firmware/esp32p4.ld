/* The loader (esp32/loader/main/app.c) reserves both ranges. */
MEMORY {
  PSRAM (rwx) : ORIGIN = 0x48010000, LENGTH = 896K
  /* _start copies this image to SRAM before the heap reuses it. */
  FAST_IMAGE (r) : ORIGIN = 0x480f0000, LENGTH = 256K
  SRAM (rwx) : ORIGIN = 0x4ff72000, LENGTH = 224K
}
/* Keep the additional hot code contiguous with .fast
   both in the image and at run time so _start uses one copy. */
SECTIONS {
  .p4_fast : ALIGN(4) {
    *(.text.*x86*mmu*read_system_descriptor* .text.*x86*cpu*LazyFlags*materialized*)
    *(.text.*HostBus*read_phys_u* .text.*HostBus*ioram_page* .text.*HostBus*probe_phys_write_u8*)
    *(.text.*HostBus*before_decoded_write* .text.*HostBus*fetch_backing_token*)
    *(.text.*x86*interp*execute_0f* .text.*Machine*run_until_serial_output* .text.*PcVga*legacy_write_u8*)
    *(.text.*x86*interp*push_frame_value* .text.*x86*interp*group_imm16* .text.*x86*interp*shift_rm16*)
    *(.text.*x86*interp*group_81* .text.*x86*interp*group_80* .text.*x86*interp*group_f6* .text.*x86*interp*pop_rm32*)
    *(.text.*x86*interp*fetch_immediate* .text.*x86*mmu*write_linear_u16_slow* .text.*x86*mmu*write_linear_u8_miss*)
    *(.text.*x86*interp*shift_rm8* .text.*x86*interp*group_f7_16*)
    *(.text.*x86*interp*execute_scalar_io* .text.*x86*interp*check_io_permission* .text.*HostBus*io_read_u8*)
    *(.text.*x86*interp*deliver_interrupt_event* .text.*x86*interp*iret* .text.*x86*interp*pop_rm16*)
    *(.text.*x86*interp*probe_stack_write* .text.*x86*interp*read_stack_frame_u16* .text.*x86*interp*commit_pending_stack_writes*)
    *(.text.*x86*interp*far_branch* .text.*x86*interp*code_branch_cache*)
    *(.text.*x86*interp*descriptor_loadable_for_segment* .text.*x86*interp*mark_segment_accessed* .text.*x86*interp*load_far_pointer*)
    *(.text.*x86*interp*lods* .text.*x86*interp*pusha32* .text.*x86*interp*popfw*)
    *(.text.*x86*mmu*finish_cached_translation* .text.*x86*mmu*read_linear_u16* .text.*x86*mmu*read_linear_u8_miss* .text.*x86*mmu*write_linear_u32_slow*)
    *(.text.*HostBus*write_phys_u* .text.*HostBus*prepare_watched_write* .text.*HostBus*before_phys_write*)
    *(.text.*PcVga*legacy_read_u8* .text.*PcVga*load_latch* .text.*PcVga*text_snapshot*)
    *(.text.*rv32*runtime*Engine*revalidate* .text.*rv32*runtime*Engine*clear_table*)
    *(.text.*jit*decode*read_block* .text.memcmp)
    *(.text.*x86*interp*prepare_code_branch* .text.*x86*interp*read_stack_frame_u32* .text.*x86*interp*enter16*)
    *(.text.*x86*interp*push_interrupt_frame* .text.*x86*interp*continue_after_interrupt_shadow*)
    *(.text.*x86*interp*shift_rm32* .text.*x86*interp*set_double_shift_flags* .text.*x86*interp*decode_rm_offset*)
    *(.text.*x86*interp*scas* .text.*x86*mmu*read_linear_u32_slow* .text.*handle_non_running_step*)
    *(.text.*HostBus*device_write_width_supported* .text.*HostBus*begin_io_instruction* .text.*HostBus*write_phys_ram_repeat*)
    *(.text.*PcVga*io_read_u8* .text.*PcVga*io_write_u8*)
    . = ALIGN(4);
    __fast_end = .;
  } > SRAM AT > FAST_IMAGE
}
INSERT AFTER .fast;
INCLUDE esp32/firmware/sections.ld
ASSERT(LOADADDR(.p4_fast) == LOADADDR(.fast) + SIZEOF(.fast), "noncontiguous SRAM image")
ASSERT(ADDR(.p4_fast) == ADDR(.fast) + SIZEOF(.fast), "noncontiguous SRAM code")
