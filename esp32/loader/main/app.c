// ESP32-S31 and ESP32-P4 v3. Load r86 from UART0 or the NestStation app
// into PSRAM and run it on core 1. Only the flash app writes the SD image.
#include <stdio.h>
#include <string.h>
#include "driver/uart.h"
#include "esp_err.h"
#include "esp_heap_caps.h"
#include "esp_rom_crc.h"
#include "esp_rom_sys.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "heap_memory_layout.h"
#include "rom/cache.h"
#include "soc/soc.h"
#ifdef R86_NESTSTATION
#include "esp_private/esp_cache_private.h"
#include "miniz.h"
#include "neststation.h"
#endif

#if CONFIG_APP_BUILD_TYPE_RAM
// The stock RAM-app startup clears flash protection bits through WREN/WRSR.
// This strong definition replaces the weak one, so flash is never written.
esp_err_t bootloader_flash_unlock(void) { return ESP_OK; }
#endif

// The map of esp32/firmware/loader.rs. FAST is the SRAM region of the chip's
// linker script: internal memory for the hottest functions, kept out of the heap.
#if CONFIG_IDF_TARGET_ESP32P4
#define FAST 0x4ff72000
#define PROGRAM_BYTES (1152 << 10)
#define GUEST_OFFSET (7 << 20)
#else
#define FAST 0x2f042000
#define PROGRAM_BYTES (1792 << 10)
#define GUEST_OFFSET 0x7c0000
#endif
#define FAST_END (FAST + (224 << 10))
SOC_RESERVE_MEMORY_REGION(FAST, FAST_END, r86_fast);
#define PROGRAM ((uint8_t *)SOC_EXTRAM_LOW + 0x10000)
#define STACK (640 << 10)
#define STACK_AT ((StackType_t *)(SOC_EXTRAM_LOW + GUEST_OFFSET - (2 << 20) - STACK))
#define GUEST ((uint8_t *)SOC_EXTRAM_LOW + GUEST_OFFSET)
#define BAUD 921600
#define CHUNK 8192
#define SEND 1024
#define TRIES 5

struct file { const uint8_t *at; size_t len; };
struct host {
    void (*print)(const uint8_t *, size_t);
    int32_t (*read)(uint32_t, uint8_t *, size_t);
    void (*save)(const char *, const uint8_t *, size_t);
    void (*publish)(const uint8_t *, size_t);
    uint64_t (*cycles)(void);
    void (*finish)(uint32_t);
    uint32_t sectors, guest_mib;
    struct file files[2];
#ifdef R86_NESTSTATION
    uint32_t (*micros)(void);
    uint32_t (*input)(void);
    bool (*ready)(void);
    void (*submit)(const void *, nest_draw_t);
    int32_t (*write)(uint32_t, const uint8_t *, size_t);
    int32_t (*flush)(void);
#endif
};

static uint32_t disk_reads, disk_bytes, disk_retries;
static uint64_t disk_micros;

static void print(const uint8_t *text, size_t len) { uart_write_bytes(UART_NUM_0, text, len); }
void say(const char *text) { print((const uint8_t *)text, strlen(text)); }

void fail(const char *what, int code) {
    char line[96];
    snprintf(line, sizeof line, "loader: FAILED %.52s (%d)\n[done]\n", what, code);
    say(line);
    for (;;) vTaskDelay(1000);
}

// "\x01READ <sector> <len>\n"; the host answers `len` bytes and their CRC-32.
static bool read_part(uint32_t sector, uint8_t *to, size_t len) {
    char line[40];
    uint32_t crc;
    snprintf(line, sizeof line, "\001READ %u %u\n", (unsigned)sector, (unsigned)len);
    say(line);
    return uart_read_bytes(UART_NUM_0, to, len, pdMS_TO_TICKS(2000)) == (int)len
        && uart_read_bytes(UART_NUM_0, &crc, sizeof crc, pdMS_TO_TICKS(200)) == sizeof crc
        && esp_rom_crc32_le(0, to, len) == crc;
}

static int32_t serial_read(uint32_t sector, uint8_t *to, size_t len) {
    for (size_t done = 0; done < len;) {
        size_t part = len - done < CHUNK ? len - done : CHUNK;
        for (int tries = TRIES; !read_part(sector + done / 512, to + done, part);) {
            if (!--tries) return -1;
            disk_retries++;
            vTaskDelay(pdMS_TO_TICKS(200)); // Let a late answer end.
            uart_flush_input(UART_NUM_0);
        }
        done += part;
    }
    return 0;
}

static int32_t (*read_sectors)(uint32_t, uint8_t *, size_t) = serial_read;

static int32_t disk_read(uint32_t sector, uint8_t *to, size_t len) {
    uint64_t start = esp_timer_get_time();
    if (read_sectors(sector, to, len)) return -1;
    disk_reads++;
    disk_bytes += len;
    disk_micros += esp_timer_get_time() - start;
    return 0;
}

// "\x01FILE <name> <len>\n", then chunks: offset, up to SEND bytes, and the
// CRC-32 of both. The host answers k; without it the chunk is sent again.
static void save(const char *name, const uint8_t *data, size_t len) {
    char line[64];
    snprintf(line, sizeof line, "\001FILE %s %u\n", name, (unsigned)len);
    say(line);
    for (uint32_t done = 0; done < len; done += SEND) {
        size_t part = len - done < SEND ? len - done : SEND;
        uint32_t crc = esp_rom_crc32_le(esp_rom_crc32_le(0, (uint8_t *)&done, 4), data + done, part);
        uint8_t answer = 0;
        for (int tries = 4 * TRIES; answer != 'k' && tries; tries--) {
            uart_flush_input(UART_NUM_0);
            print((uint8_t *)&done, 4);
            print(data + done, part);
            print((uint8_t *)&crc, 4);
            uart_read_bytes(UART_NUM_0, &answer, 1, pdMS_TO_TICKS(1000));
        }
        if (answer != 'k') return;
    }
}

// The P4 also caches internal SRAM; its L1 instruction cache fills from L2.
static void publish(const uint8_t *start, size_t len) {
    uint32_t at = (uint32_t)start & ~63u, size = (((uint32_t)start + len + 63) & ~63u) - at;
#ifdef R86_NESTSTATION
    // Core 0 calls esp_cache_msync on the DPI buffer. Serialize both ROM
    // operations with its writeback through IDF's cache sync lock.
    esp_cache_sync_ops_enter_critical_section();
#endif
    Cache_WriteBack_Addr(CACHE_MAP_L1_DCACHE, at, size);
    Cache_Invalidate_Addr(CACHE_MAP_L1_ICACHE_MASK, at, size);
    __asm__ volatile("fence.i" ::: "memory");
#ifdef R86_NESTSTATION
    esp_cache_sync_ops_exit_critical_section();
#endif
}

// CPU cycles, without the time spent waiting for the host's disk.
static uint64_t cycles(void) {
    return (esp_timer_get_time() - disk_micros) * CONFIG_ESP_DEFAULT_CPU_FREQ_MHZ;
}

static void finish(uint32_t pass) {
#ifdef R86_NESTSTATION
    nest_report();
#endif
    char line[160];
    snprintf(line, sizeof line, "loader: %s; disk %u reads, %u KiB, %u ms, %u retries; stack left %u\n[done]\n",
             pass ? "pass" : "FAILED", (unsigned)disk_reads, (unsigned)(disk_bytes >> 10),
             (unsigned)(disk_micros / 1000), (unsigned)disk_retries, (unsigned)uxTaskGetStackHighWaterMark(NULL));
    say(line);
    for (;;) vTaskDelay(1000);
}

#ifdef R86_NESTSTATION
static uint32_t micros(void) { return esp_timer_get_time(); }
#endif
static struct host host = {
    .print = print, .read = disk_read, .save = save,
    .publish = publish, .cycles = cycles, .finish = finish,
#ifdef R86_NESTSTATION
    .micros = micros, .input = nest_input, .ready = nest_ready, .submit = nest_submit,
#if CONFIG_APP_BUILD_TYPE_APP_2NDBOOT
    .write = card_write, .flush = card_flush,
#endif
#endif
};

static void run(void *unused) { ((void (*)(struct host *))PROGRAM)(&host); }

#if CONFIG_APP_BUILD_TYPE_RAM
static void receive(uint8_t *to, size_t len) {
    for (size_t done = 0; done < len;) {
        size_t part = len - done < CHUNK ? len - done : CHUNK;
        int got = uart_read_bytes(UART_NUM_0, to + done, part, pdMS_TO_TICKS(10000));
        if (got != (int)part) fail("serial data", got);
        done += part;
        say("k");
    }
}
#endif

void app_main(void) {
    extern int _heap_start;
    uart_config_t config = {.baud_rate = 115200, .data_bits = UART_DATA_8_BITS, .parity = UART_PARITY_DISABLE,
                            .stop_bits = UART_STOP_BITS_1, .flow_ctrl = UART_HW_FLOWCTRL_DISABLE,
                            .source_clk = UART_SCLK_DEFAULT};
    ESP_ERROR_CHECK(uart_driver_install(UART_NUM_0, 2 * CHUNK, 0, 0, NULL, 0));
    ESP_ERROR_CHECK(uart_param_config(UART_NUM_0, &config));
    if ((uint32_t)&_heap_start > FAST) fail("loader overlaps r86's SRAM", (int)&_heap_start);
#ifdef R86_NESTSTATION
    // Keep the last MiB for two 480x480 RGB565 frame buffers.
    size_t available = GUEST_OFFSET + (24 << 20);
#else
    size_t available = heap_caps_get_largest_free_block(MALLOC_CAP_SPIRAM);
#endif
    uint8_t *psram = heap_caps_malloc(available, MALLOC_CAP_SPIRAM);
    if (!psram) fail("PSRAM allocation", available);
    uint8_t *end = psram + heap_caps_get_allocated_size(psram);
    if (psram > PROGRAM || end < GUEST + (1 << 20)) fail("PSRAM map", (int)psram);
    host.guest_mib = (end - GUEST) >> 20;
#ifdef R86_NESTSTATION
    nest_init();
#endif
    // R86C carries the serial disk's sector count. R86Z sends a zlib program
    // and the length of an optional SD path after run.txt and keys.txt.
    uint32_t header[6];
#if CONFIG_APP_BUILD_TYPE_RAM
    say("loader: ready\n");
    uart_wait_tx_done(UART_NUM_0, portMAX_DELAY);
    uart_set_baudrate(UART_NUM_0, BAUD);
    receive((uint8_t *)header, sizeof header);
#else
    // The flash app embeds exactly one R86Z request from board.py --pack.
    extern const uint8_t _binary_autorun_start[], _binary_autorun_end[];
    size_t length = _binary_autorun_end - _binary_autorun_start;
    if (length < sizeof header) fail("short autorun header", length);
    memcpy(header, _binary_autorun_start, sizeof header);
    if (header[0] != 0x5238365a || !header[1] || header[3] || header[4]) fail("autorun header", header[0]);
    say("loader: flash boot\n");
#endif
    bool sd = false;
#ifdef R86_NESTSTATION
#if CONFIG_APP_BUILD_TYPE_RAM
    if (header[0] == 0x52383650) {
        nest_probe();
        card_probe(header[1] == 1);
        finish(1);
    }
#endif
    sd = header[0] == 0x5238365a;
#endif
    size_t path = sd ? header[4] : 0;
    if (path > 511) fail("SD path", path);
    if ((!sd && header[0] != 0x52383643) || header[1] > PROGRAM_BYTES ||
        header[2] > 32768 || header[3] > 32768 - header[2]) fail("header", header[0]);
    size_t text = header[2] + header[3] + path;
    uint8_t *files = heap_caps_malloc(text + 1, MALLOC_CAP_INTERNAL);
    if (!files) fail("memory", text);
#if CONFIG_APP_BUILD_TYPE_RAM
    uint8_t *payload = PROGRAM;
#ifdef R86_NESTSTATION
    // Leave space for the ROM inflater before the compressed serial data.
    if (sd) payload = GUEST + sizeof(tinfl_decompressor);
#endif
    receive(payload, header[1]);
    receive(files, text);
#else
    if (length != sizeof header + header[1] + text) fail("autorun size", length);
    const uint8_t *payload = _binary_autorun_start + sizeof header;
    memcpy(files, payload + header[1], text);
#endif
    uint32_t crc = esp_rom_crc32_le(esp_rom_crc32_le(0, payload, header[1]), files, text);
    if (crc != header[5]) fail("checksum", crc);
    host.files[0] = (struct file){files, header[2]};
    host.files[1] = (struct file){files + header[2], header[3]};
    host.sectors = header[4];
#ifdef R86_NESTSTATION
    if (sd) {
        if (header[1]) {
            // r86 clears guest RAM before use. The inflater alone would
            // exceed the main task's stack.
            tinfl_decompressor *state = (void *)GUEST;
            tinfl_init(state);
            size_t input = header[1], output = PROGRAM_BYTES;
            int flags = TINFL_FLAG_PARSE_ZLIB_HEADER | TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
            int status = tinfl_decompress(state, payload, &input, PROGRAM, PROGRAM, &output, flags);
            if (status != TINFL_STATUS_DONE || input != header[1] || !output)
                fail("firmware decompression", status);
        }
        files[text] = 0;
        host.sectors = card_open((char *)files + text - path, host.write != NULL);
        read_sectors = card_read;
        if (!header[1]) {
            card_check(PROGRAM, 65536);
            finish(1);
        }
    }
#endif
    if (!header[1] || !host.sectors) fail("empty program or disk", 0);
    publish(PROGRAM, PROGRAM_BYTES);
    char memory[96];
    snprintf(memory, sizeof memory, "\nloader: running; up to %u MiB for the guest, free SRAM %u\n",
             (unsigned)host.guest_mib, (unsigned)heap_caps_get_free_size(MALLOC_CAP_INTERNAL));
    say(memory);
    static StaticTask_t task;
    if (!xTaskCreateStaticPinnedToCore(run, "r86", STACK, NULL, 5, STACK_AT, &task, 1)) fail("task", 0);
}
