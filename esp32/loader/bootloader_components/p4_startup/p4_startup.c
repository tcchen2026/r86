#include "esp_rom_sys.h"

// On the NestStation P4 v3.2 the stock 1 ms DCDC settling time can cause
// a fault just as the old regulator turns off. Keep the separate 10 us delay.
void r86_rtc_delay_us(uint32_t us) {
    esp_rom_delay_us(us == 1000 ? 2000 : us);
}
