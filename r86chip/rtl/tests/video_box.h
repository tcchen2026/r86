// CPU-side timing for a checked packed RGB565 PC replay. The store mirror
// includes dirty cache lines. Check it against RAM after the diagnostic sync.
#pragma once
#include <algorithm>
#include <cstdint>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>

struct VideoBox {
    static constexpr size_t pitch = 640, rows = 340, bytes = pitch * rows * 2;
    size_t base, x, y, width, height;
    uint64_t first = 0, last = 0;
    std::vector<uint8_t> initial, pixels, before_sync;

    void start(const std::vector<uint8_t>& ram, size_t video, size_t guest, char** box) {
        base = video;
        x = std::stoul(box[0]);
        y = std::stoul(box[1]);
        width = std::stoul(box[2]);
        height = std::stoul(box[3]);
        if (video % 4 || guest - video < bytes || x >= pitch || y >= rows ||
            !width || width > pitch - x || !height || height > rows - y)
            throw std::runtime_error("invalid RGB565 video rectangle");
        initial.assign(ram.begin() + base, ram.begin() + base + bytes);
        pixels = initial;
    }

    void report(const std::vector<uint8_t>& ram) const {
        if (before_sync.empty() || !std::equal(pixels.begin(), pixels.end(), ram.begin() + base))
            throw std::runtime_error("video stores disagree with synchronized RAM");
        size_t changed = 0, stale = 0;
        for (size_t row = y; row < y + height; ++row) {
            for (size_t col = x; col < x + width; ++col) {
                size_t i = 2 * (row * pitch + col);
                changed += pixels[i] != initial[i] || pixels[i+1] != initial[i+1];
                stale += pixels[i] != before_sync[i] || pixels[i+1] != before_sync[i+1];
            }
        }
        std::cout << "\"video_box\":{\"x\":" << x << ",\"y\":" << y
                  << ",\"width\":" << width << ",\"height\":" << height
                  << ",\"first_change\":" << first << ",\"last_change\":" << last
                  << ",\"changed_pixels\":" << changed << ",\"stale_pixels\":" << stale << "},";
    }
};

static VideoBox screen;

extern "C" void video_store(unsigned long long tick, unsigned address, unsigned value, unsigned mask) {
    if (screen.pixels.empty()) return;
    const size_t offset = address - screen.base;
    if (offset >= screen.pixels.size()) return;
    const size_t row = offset / (2 * VideoBox::pitch);
    for (unsigned lane = 0; lane < 4; ++lane) {
        const auto byte = uint8_t(value >> (8 * lane));
        if (!(mask & (1u << lane)) || screen.pixels[offset + lane] == byte) continue;
        screen.pixels[offset + lane] = byte;
        const size_t col = (offset + lane) / 2 % VideoBox::pitch;
        if (col >= screen.x && col < screen.x + screen.width &&
            row >= screen.y && row < screen.y + screen.height) {
            if (!screen.first) screen.first = tick;
            screen.last = tick;
        }
    }
}
