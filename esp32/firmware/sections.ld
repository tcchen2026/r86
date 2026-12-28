ENTRY(_start)
/* Layout for esp32s31.ld and esp32p4.ld, which define PSRAM and SRAM. */
SECTIONS {
  /* `_start` copies .fast from PSRAM. */
  .entry : { KEEP(*(.text.entry)) } > PSRAM
  /* Code every guest runs all the time: the interpreter loop, guest memory and
     segment access, and the JIT's dispatcher. Without it most of the time goes
     to instruction-cache fills from PSRAM. Page misses and rare paths stay. */
  .fast : ALIGN(4) {
    __fast_start = .;
    *(.text.*Interpreter*run_batch_inner*)
    ASSERT(. > __fast_start, "the interpreter is missing from .fast")
    *(.text.*rv32*runtime*Engine*run_batch* .text.*rv32*runtime*Engine*invoke*)
    *(.text.*rv32*runtime*Engine*lookup* .text.*rv32*runtime*Engine*probe*)
    *(.text.*rv32*runtime*Engine*publish* .text.*rv32*runtime*Engine*sync*)
    *(.text.*rv32*runtime*Engine*load* .text.*rv32*runtime*Engine*commit* .text.*rv32*runtime*load_segment*)
    *(.text.*rv32*store*Store*find* .text.*rv32*lower*status* .text.*rv32*lower*Frame*set_segment*)
    *(.text.*Interpreter*run_one* .text.*Interpreter*run_cold* .text.*Interpreter*run_batch17h*)
    *(.text.*x86*interp*try_load_cached_segment* .text.*x86*interp*pop_segment* .text.*x86*interp*push_segment*)
    *(.text.*x86*interp*resolve_code_branch* .text.*x86*interp*far_ret* .text.*x86*interp*far_call* .text.*x86*interp*call_far*)
    *(.text.*HostBus*classify_phys* .text.*PcVga*memory_read* .text.*x86*interp*movs* .text.*x86*interp*stos*)
    *(.text.*x86*mmu*probe_linear_write_u8_at* .text.*x86*mmu*probe_contiguous* .text.*x86*mmu*write_probed_phys_u*)
    *(.text.*HostBus*jit_code_stamp* .text.*HostBus*batch_*)
    *(.text.*x86*interp*decode_mem_addr* .text.*x86*interp*fetch_u8* .text.*x86*interp*stack_linear*)
    *(.text.*x86*interp*read_mem_* .text.*x86*interp*write_mem_* .text.*x86*interp*system_read_*)
    *(.text.*x86*interp*push_u* .text.*x86*interp*pop_u* .text.*x86*interp*check_data_segment*)
    *(.text.*x86*interp*load_segment* .text.*x86*interp*resolve_segment* .text.*x86*interp*fetch_descriptor*)
    *(.text.*x86*mmu*read_linear_*at_priv* .text.*x86*mmu*read_linear_u817h*)
    *(.text.*x86*mmu*write_linear_u817h* .text.*x86*mmu*write_linear_u1617h*)
    *(.text.*x86*mmu*translate_* .text.*x86*mmu*fill_linear_*)
    *(.text.*x86*cpu*Cpu*update_flat* .text.*x86*cpu*Cpu*materialize_flags* .text.*x86*cpu*Cpu*set_flag*)
    *(.text.memcpy .text.memset .text.*compiler_builtins*memcpy* .text.*compiler_builtins*memset*)
    . = ALIGN(4);
    PROVIDE(__fast_end = .);
  } > SRAM AT > FAST_IMAGE
  __fast_load = LOADADDR(.fast);
  .text : { *(.text .text.*) } > PSRAM
  .rodata : { *(.rodata .rodata.* .srodata .srodata.*) } > PSRAM
  .data : { *(.data .data.* .sdata .sdata.*) . = ALIGN(4); } > PSRAM
  .bss (NOLOAD) : ALIGN(4) { __bss_start = .; *(.sbss .sbss.* .bss .bss.* COMMON) . = ALIGN(4); __bss_end = .; } > PSRAM
  /DISCARD/ : { *(.eh_frame*) }
}
