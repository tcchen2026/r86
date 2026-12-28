# The bootloader can pull in rtc_clk_init after scanning this archive.
idf_component_register(SRCS "p4_startup.c" PRIV_REQUIRES esp_hw_support esp_rom WHOLE_ARCHIVE)

# Only change the regulator handover in the P4 clock initializer.
idf_component_get_property(hw esp_hw_support COMPONENT_LIB)
set_property(SOURCE "${IDF_PATH}/components/esp_hw_support/port/esp32p4/rtc_clk_init.c"
    TARGET_DIRECTORY ${hw} APPEND PROPERTY COMPILE_DEFINITIONS
    esp_rom_delay_us=r86_rtc_delay_us)
