idf_component_register(SRCS "app.c"
    PRIV_REQUIRES esp_psram bootloader_support esp_rom esp_mm heap spi_flash esp_timer
                  esp_driver_uart freertos)
