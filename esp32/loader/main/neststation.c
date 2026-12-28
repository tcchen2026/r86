// OSPTEK NestStation P4+C5. Keep the speaker amplifier disabled.
#include <stdio.h>
#include <stdatomic.h>
#include "driver/gpio.h"
#include "esp_adc/adc_oneshot.h"
#include "esp_lcd_mipi_dsi.h"
#include "esp_lcd_panel_io.h"
#include "esp_lcd_panel_ops.h"
#include "esp_ldo_regulator.h"
#include "esp_rom_crc.h"
#include "esp_timer.h"
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "neststation.h"
#include "st7102.h"

static esp_lcd_panel_handle_t panel;
static uint16_t *frames[2];
static atomic_uint refreshes;
static unsigned back = 1;
static unsigned last_flip;
static uint32_t frame_start, frame_count;
static uint64_t frame_us;
static TaskHandle_t display_task;
static _Atomic(nest_draw_t) pending;
static const void *snapshot;
static const uint8_t buttons[] = {2, 30, 34, 28, 32, 22, 3};
static adc_oneshot_unit_handle_t stick;
static adc_channel_t axes[2];
static int center[2];

static bool IRAM_ATTR refreshed(esp_lcd_panel_handle_t p, esp_lcd_dpi_panel_event_data_t *event,
                                void *arg) {
    atomic_fetch_add_explicit(&refreshes, 1, memory_order_relaxed);
    return false;
}

static void display_init(void) {
    esp_ldo_channel_handle_t supply;
    const esp_ldo_channel_config_t power = {.chan_id = 3, .voltage_mv = 2500};
    CHECK(esp_ldo_acquire_channel(&power, &supply));
    esp_lcd_dsi_bus_handle_t bus;
    const esp_lcd_dsi_bus_config_t bus_config = {.num_data_lanes = 2, .lane_bit_rate_mbps = 620};
    CHECK(esp_lcd_new_dsi_bus(&bus_config, &bus));
    esp_lcd_panel_io_handle_t io;
    const esp_lcd_dbi_io_config_t dbi = {.lcd_cmd_bits = 8, .lcd_param_bits = 8};
    CHECK(esp_lcd_new_panel_io_dbi(bus, &dbi, &io));
    uint8_t id[3];
    CHECK(esp_lcd_panel_io_rx_param(io, 0x04, id, sizeof id));

    const esp_lcd_dpi_panel_config_t dpi = {
        .dpi_clock_freq_mhz = 30, .in_color_format = LCD_COLOR_FMT_RGB565, .num_fbs = 2,
        .video_timing = {
            .h_size = 480, .v_size = 480,
            .hsync_back_porch = 140, .hsync_pulse_width = 2, .hsync_front_porch = 120,
            .vsync_back_porch = 8, .vsync_pulse_width = 4, .vsync_front_porch = 200,
        },
    };
    CHECK(esp_lcd_new_panel_dpi(bus, &dpi, &panel));
    CHECK(esp_lcd_panel_io_tx_param(io, 0x01, NULL, 0));
    vTaskDelay(pdMS_TO_TICKS(120));
    for (size_t i = 0; i < sizeof st7102;) {
        uint8_t cmd = st7102[i++], len = st7102[i++];
        CHECK(esp_lcd_panel_io_tx_param(io, cmd, st7102 + i, len));
        i += len;
    }
    CHECK(esp_lcd_panel_io_tx_param(io, 0x11, NULL, 0));
    vTaskDelay(pdMS_TO_TICKS(120));
    CHECK(esp_lcd_panel_io_tx_param(io, 0x29, NULL, 0));
    vTaskDelay(pdMS_TO_TICKS(20));
    // Read DCS state before switching the link to video mode.
    uint8_t power_mode = 0, pixel_format = 0;
    CHECK(esp_lcd_panel_io_rx_param(io, 0x0a, &power_mode, 1));
    CHECK(esp_lcd_panel_io_rx_param(io, 0x0c, &pixel_format, 1));
    const esp_lcd_dpi_panel_event_callbacks_t callbacks = {.on_frame_buf_complete = refreshed};
    CHECK(esp_lcd_dpi_panel_register_event_callbacks(panel, &callbacks, NULL));
    CHECK(esp_lcd_dpi_panel_get_frame_buffer(panel, 2, (void **)&frames[0], (void **)&frames[1]));
    CHECK(esp_lcd_panel_init(panel));
    vTaskDelay(pdMS_TO_TICKS(100));
    char line[96];
    unsigned count = atomic_load(&refreshes);
    snprintf(line, sizeof line, "lcd: id %02x%02x%02x, power %02x format %02x, 480x480 RGB565, %u frames in 100 ms\n",
             id[0], id[1], id[2], power_mode, pixel_format, count);
    say(line);
    if (!count) fail("LCD DMA", 0);
}

bool nest_ready(void) {
    // Allow for a DMA completion already pending at the time of the flip.
    return !atomic_load_explicit(&pending, memory_order_acquire)
        && atomic_load(&refreshes) - last_flip >= 2;
}

static void flip(void) {
    CHECK(esp_lcd_panel_draw_bitmap(panel, 0, 0, 480, 480, frames[back]));
    last_flip = atomic_load(&refreshes);
    back ^= 1;
    frame_us += (uint32_t)esp_timer_get_time() - frame_start;
    frame_count++;
}

// A single job owns the detached snapshot until the flip. The emulator
// never waits for the LCD or shares live VGA state with this task.
static void display_loop(void *unused) {
    for (;;) {
        ulTaskNotifyTake(pdTRUE, portMAX_DELAY);
        nest_draw_t draw = atomic_load_explicit(&pending, memory_order_acquire);
        frame_start = esp_timer_get_time();
        draw(snapshot, frames[back]);
        flip();
        atomic_store_explicit(&pending, NULL, memory_order_release);
    }
}

void nest_submit(const void *data, nest_draw_t draw) {
    snapshot = data;
    atomic_store_explicit(&pending, draw, memory_order_release);
    xTaskNotifyGive(display_task);
}

void nest_report(void) {
    while (atomic_load_explicit(&pending, memory_order_acquire)) vTaskDelay(1);
    if (!frame_count) return;
    char line[112];
    uint32_t crc = esp_rom_crc32_le(0, (const uint8_t *)frames[back ^ 1], 480 * 480 * 2);
    snprintf(line, sizeof line, "lcd: %u frames, %u ms rendering, last crc32=%08x, stack left %u\n",
             (unsigned)frame_count, (unsigned)(frame_us / 1000), (unsigned)crc,
             (unsigned)uxTaskGetStackHighWaterMark(display_task));
    say(line);
}

static int axis(unsigned i) {
    int value;
    CHECK(adc_oneshot_read(stick, axes[i], &value));
    return value;
}

static void input_init(void) {
    gpio_config_t keys = {.mode = GPIO_MODE_INPUT, .pull_up_en = GPIO_PULLUP_ENABLE};
    for (unsigned i = 0; i < sizeof buttons; i++) keys.pin_bit_mask |= 1ULL << buttons[i];
    CHECK(gpio_config(&keys));
    const adc_oneshot_unit_init_cfg_t unit = {.unit_id = ADC_UNIT_2};
    const adc_oneshot_chan_cfg_t channel = {.atten = ADC_ATTEN_DB_12, .bitwidth = ADC_BITWIDTH_DEFAULT};
    CHECK(adc_oneshot_new_unit(&unit, &stick));
    for (unsigned i = 0; i < 2; i++) {
        adc_unit_t id;
        CHECK(adc_oneshot_io_to_channel(49 + i, &id, &axes[i]));
        if (id != unit.unit_id) fail("stick ADC unit", id);
        CHECK(adc_oneshot_config_channel(stick, axes[i], &channel));
        int sum = 0;
        for (int j = 0; j < 16; j++) sum += axis(i);
        center[i] = sum / 16;
    }
}

// Low bits are SW1..6 and the stick button. The next two bytes are signed
// horizontal and vertical mouse deltas, positive right and down.
static int motion(unsigned i) {
    int delta = axis(i) - center[i];
    unsigned d = delta < 0 ? -delta : delta;
    if (d <= 140) return 0;
    if (d > 1700) d = 1700;
    int pixels = 1 + d * d / 240000;
    return (delta < 0) != (i == 1) ? -pixels : pixels;
}

uint32_t nest_input(void) {
    static uint32_t stable, previous, since[sizeof buttons];
    uint32_t now = esp_timer_get_time();
    for (unsigned i = 0; i < sizeof buttons; i++) {
        uint32_t mask = 1u << i;
        if ((!gpio_get_level(buttons[i])) != !!(previous & mask)) {
            previous ^= mask;
            since[i] = now;
        } else if (now - since[i] >= 25000) {
            stable = (stable & ~mask) | (previous & mask);
        }
    }
    return stable | ((uint8_t)motion(0) << 8) | ((uint8_t)motion(1) << 16);
}

void nest_init(void) {
    CHECK(gpio_set_level(GPIO_NUM_53, 0));
    CHECK(gpio_set_direction(GPIO_NUM_53, GPIO_MODE_OUTPUT));
    input_init();
    display_init();
    if (xTaskCreatePinnedToCore(display_loop, "lcd", 16384, NULL, 4, &display_task, 0) != pdPASS)
        fail("LCD task", 0);
    char line[96];
    snprintf(line, sizeof line, "input: ADC2 center %d %d, keys %02x, speaker off\n",
             center[0], center[1], (unsigned)nest_input() & 127);
    say(line);
}

void nest_probe(void) {
    static const uint16_t colors[] = {0xffff, 0xffe0, 0x07ff, 0x07e0, 0xf81f, 0xf800, 0x001f, 0};
    if (!nest_ready()) fail("LCD refresh", 0);
    frame_start = esp_timer_get_time();
    uint16_t *frame = frames[back];
    for (int i = 0; i < 480 * 480; i++) frame[i] = colors[i % 480 / 60];
    flip();
    uint32_t previous = ~0u;
    for (int i = 0; i < 500; i++) {
        uint32_t state = nest_input();
        if (state != previous) {
            char line[80];
            snprintf(line, sizeof line, "input: keys %02x delta %d %d\n", (unsigned)state & 127,
                     (int8_t)(state >> 8), (int8_t)(state >> 16));
            say(line);
            previous = state;
        }
        vTaskDelay(pdMS_TO_TICKS(10));
    }
}
