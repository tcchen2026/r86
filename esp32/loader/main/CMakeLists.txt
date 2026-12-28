idf_component_register(SRCS "app.c"
    PRIV_REQUIRES esp_psram bootloader_support esp_rom esp_mm heap spi_flash esp_timer
                  esp_driver_uart freertos)
if(R86_NESTSTATION)
    target_sources(${COMPONENT_LIB} PRIVATE neststation.c card.c)
    target_link_libraries(${COMPONENT_LIB} PRIVATE idf::esp_lcd idf::esp_adc
        idf::esp_driver_sdmmc idf::esp_driver_gpio idf::sdmmc idf::fatfs)
    target_compile_definitions(${COMPONENT_LIB} PRIVATE R86_NESTSTATION=1)
endif()

if(R86_AUTORUN)
    if(NOT R86_NESTSTATION OR NOT CONFIG_APP_BUILD_TYPE_APP_2NDBOOT)
        message(FATAL_ERROR "Autorun needs a NestStation flash build")
    endif()
    target_add_binary_data(${COMPONENT_LIB} "${R86_AUTORUN}" BINARY RENAME_TO autorun)
elseif(NOT CONFIG_APP_BUILD_TYPE_RAM)
    message(FATAL_ERROR "Serial loading needs a RAM build")
endif()
