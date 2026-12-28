/* The loader (esp32/loader/main/app.c) reserves both ranges. */
MEMORY {
  PSRAM (rwx) : ORIGIN = 0x50010000, LENGTH = 1792K
  SRAM (rwx) : ORIGIN = 0x2f042000, LENGTH = 224K
}
REGION_ALIAS("FAST_IMAGE", PSRAM)
INCLUDE esp32/firmware/sections.ld
