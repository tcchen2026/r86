// NestStation SDMMC slot 0. Use FatFs directly, without formatting or a VFS.
#include <stdio.h>
#include <strings.h>
#include <string.h>
#include "driver/gpio.h"
#include "driver/sdmmc_host.h"
#include "sdmmc_cmd.h"
#include "sd_pwr_ctrl_by_on_chip_ldo.h"
#include "esp_heap_caps.h"
#include "esp_rom_crc.h"
#include "ff.h"
#include "diskio_sdmmc.h"
#include "neststation.h"

static void mount_card(void) {
    static FATFS fs;
    static sdmmc_card_t card;
    sdmmc_host_t host = SDMMC_HOST_DEFAULT();
    host.slot = SDMMC_HOST_SLOT_0;
    host.max_freq_khz = SDMMC_FREQ_HIGHSPEED;
    // LDO4 powers the SD pins. GPIO45 can read high even with a card in.
    const sd_pwr_ctrl_ldo_config_t power = {.ldo_chan_id = 4};
    CHECK(sd_pwr_ctrl_new_on_chip_ldo(&power, &host.pwr_ctrl_handle));
    const gpio_config_t detect = {.pin_bit_mask = 1ULL << 45, .mode = GPIO_MODE_INPUT};
    CHECK(gpio_config(&detect));
    host.unaligned_multi_block_rw_max_chunk_size = 8;
    host.dma_aligned_buffer = heap_caps_aligned_alloc(64, 4096, MALLOC_CAP_DMA | MALLOC_CAP_INTERNAL);
    if (!host.dma_aligned_buffer) fail("SD DMA", 0);
    sdmmc_slot_config_t slot = SDMMC_SLOT_CONFIG_DEFAULT();
    slot.width = 4; // CLK 43, CMD 44, D0-D3 39-42.
    CHECK(sdmmc_host_init());
    CHECK(sdmmc_host_init_slot(host.slot, &slot));
    int result = sdmmc_card_init(&host, &card);
    if (result) fail("SD init", result);
    ff_diskio_register_sdmmc(0, &card);
    char line[100];
    snprintf(line, sizeof line, "sd: %u MiB, %d kHz, %u-bit, CD=%d\n", (unsigned)(card.csd.capacity / 2048),
             card.real_freq_khz, 1u << card.log_bus_width, gpio_get_level(GPIO_NUM_45));
    say(line);
    CHECK(f_mount(&fs, "0:", 1));
}

// A probe must never overwrite a file left by an interrupted test.
static void test_write(void) {
    static const char path[] = "0:/R86TEST.TMP";
    FIL file = {0}; // ESP-IDF's FatFs allocates buf when the pointer is null.
    uint8_t data[1024], copy[sizeof data];
    UINT bytes;
    for (size_t i = 0; i < sizeof data; i++) data[i] = i ^ (i >> 8);
    CHECK(f_open(&file, path, FA_CREATE_NEW | FA_WRITE));
    bool ok = f_write(&file, data, sizeof data, &bytes) == FR_OK && bytes == sizeof data;
    if (f_close(&file) != FR_OK) ok = false;
    if (ok && f_open(&file, path, FA_READ) == FR_OK) {
        ok = f_read(&file, copy, sizeof copy, &bytes) == FR_OK && bytes == sizeof copy
             && memcmp(data, copy, sizeof data) == 0;
        if (f_close(&file) != FR_OK) ok = false;
    } else {
        ok = false;
    }
    CHECK(f_unlink(path));
    if (!ok) fail("SD readback", 0);
    say("sd: wrote and verified 1024 bytes, removed R86TEST.TMP\n");
}

static void list_disks(char *path, size_t used, int depth) {
    FF_DIR dir = {0};
    FILINFO file;
    CHECK(f_opendir(&dir, path));
    for (;;) {
        CHECK(f_readdir(&dir, &file));
        if (!file.fname[0]) break;
        size_t n = strlen(file.fname);
        if (used + n + 2 > 512) continue;
        memcpy(path + used, file.fname, n + 1);
        const char *ext = strrchr(file.fname, '.');
        if (file.fattrib & AM_DIR) {
            if (depth && !(file.fattrib & (AM_HID | AM_SYS)) && file.fname[0] != '.') {
                strcpy(path + used + n, "/");
                list_disks(path, used + n + 1, depth - 1);
            }
        } else if (ext && (!strcasecmp(ext, ".vhd") || !strcasecmp(ext, ".img") ||
                          !strcasecmp(ext, ".raw") || !strcasecmp(file.fname, "R86TEST.TMP"))) {
            char line[540];
            snprintf(line, sizeof line, "sd: %u bytes %s\n", (unsigned)file.fsize, path + 3);
            say(line);
        }
    }
    CHECK(f_closedir(&dir));
}

void card_probe(bool write_test) {
    mount_card();
    char path[512] = "0:/";
    list_disks(path, 3, 2);
    if (write_test) test_write();
}

// Use FAT directory order. Stop at the first match even if opening it fails.
static bool first_image(const char *prefix, char *path) {
    FF_DIR dir = {0};
    FILINFO file;
    FRESULT status = f_opendir(&dir, prefix);
    if (status == FR_NO_PATH) return false;
    if (status != FR_OK) fail("SD directory", status);
    for (;;) {
        CHECK(f_readdir(&dir, &file));
        if (!file.fname[0]) break;
        if ((file.fattrib & (AM_DIR | AM_HID | AM_SYS)) || file.fname[0] == '.') continue;
        const char *ext = strrchr(file.fname, '.');
        if (ext && !strcasecmp(ext, ".img")) {
            snprintf(path, 512, "%s%s", prefix, file.fname);
            break;
        }
    }
    CHECK(f_closedir(&dir));
    return file.fname[0] != 0;
}

static FIL image;
// IDE requests one sector at a time. Read a 4 KiB window into DMA-capable SRAM.
#define WINDOW_SECTORS 8u
static uint8_t *window;
static uint32_t window_start = UINT32_MAX;

uint32_t card_open(const char *path, bool writable) {
    mount_card();
    char selected[512];
    if (!*path) {
        if (!first_image("0:/", selected) && !first_image("0:/r86/", selected)) fail("no SD .img", 0);
        path = selected;
    }
    const char *ext = strrchr(path, '.');
    if (!ext || (strcasecmp(ext, ".img") && strcasecmp(ext, ".raw"))) fail("expected raw image", 0);
    say("sd: image ");
    say(path);
    say("\n");
    CHECK(f_open(&image, path, writable ? FA_READ | FA_WRITE : FA_READ));
    if (!f_size(&image) || f_size(&image) % 512) fail("SD image size", f_size(&image));
    static DWORD map[66];
    map[0] = sizeof map / sizeof *map;
    image.cltbl = map;
    FRESULT status = f_lseek(&image, CREATE_LINKMAP);
    if (status == FR_NOT_ENOUGH_CORE) image.cltbl = NULL; // Traverse FAT on fragmented files.
    else if (status) fail("SD cluster map", status);
    window = heap_caps_aligned_alloc(64, 512 * WINDOW_SECTORS, MALLOC_CAP_DMA | MALLOC_CAP_INTERNAL);
    if (!window) fail("SD window", 0);
    char line[100];
    snprintf(line, sizeof line, "sd: %u sectors, %s\n", (unsigned)f_size(&image) / 512,
             writable ? "read/write" : "read-only");
    say(line);
    return f_size(&image) / 512;
}

static bool seek_image(uint32_t sector) {
    FSIZE_t pos = sector * 512;
    return f_tell(&image) == pos || (f_lseek(&image, pos) == FR_OK && f_tell(&image) == pos);
}

static int read_image(uint32_t sector, uint8_t *dest, size_t len) {
    UINT got;
    if (!seek_image(sector)) return -1;
    return f_read(&image, dest, len, &got) == FR_OK && got == len ? 0 : -1;
}

int32_t card_read(uint32_t sector, uint8_t *dest, size_t len) {
    uint32_t sectors = f_size(&image) / 512;
    if (sector >= sectors || len > f_size(&image) - sector * 512) return -1;
    if (len != 512) return read_image(sector, dest, len);
    uint32_t first = sector & ~(WINDOW_SECTORS - 1);
    if (window_start != first) {
        uint32_t count = sectors - first;
        if (count > WINDOW_SECTORS) count = WINDOW_SECTORS;
        window_start = UINT32_MAX;
        if (read_image(first, window, count * 512)) return -1;
        window_start = first;
    }
    memcpy(dest, window + (sector - first) * 512, 512);
    return 0;
}

int32_t card_write(uint32_t sector, const uint8_t *src, size_t len) {
    // Never seek past the image or extend it. A short write can change a prefix.
    if (!len || len % 512 || sector >= f_size(&image) / 512 || len > f_size(&image) - sector * 512) return -1;
    if (!seek_image(sector)) return -1;
    window_start = UINT32_MAX;
    UINT written;
    return f_write(&image, src, len, &written) == FR_OK && written == len ? 0 : -1;
}

int32_t card_flush(void) {
    return f_sync(&image) == FR_OK ? 0 : -1;
}

void card_check(uint8_t *buffer, size_t chunk) {
    uint32_t crc = 0;
    for (size_t pos = 0; pos < f_size(&image);) {
        size_t left = f_size(&image) - pos;
        size_t len = left < chunk ? left : chunk;
        CHECK(card_read(pos / 512, buffer, len));
        crc = esp_rom_crc32_le(crc, buffer, len);
        pos += len;
    }
    char line[64];
    snprintf(line, sizeof line, "sd: crc32=%08x\n", (unsigned)crc);
    say(line);
}
