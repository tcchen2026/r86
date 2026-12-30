// Verilator test for nano_video. Check TMDS against an independent serial
// recurrence, then check the decoded raster, starvation and frame recovery.
#include "Vnano_video.h"
#include <cstdint>
#include <iostream>
#include <stdexcept>

static void require(bool condition, const char *message) {
    if (!condition) throw std::runtime_error(message);
}

static unsigned encode(unsigned byte, int &bias) {
    const int ones = __builtin_popcount(byte);
    bool use_xor = ones < 4 || (ones == 4 && (byte & 1));
    unsigned low = byte & 1;
    for (unsigned i = 1; i < 8; ++i) {
        unsigned b = ((low >> (i-1)) ^ (byte >> i) ^ !use_xor) & 1;
        low |= b << i;
    }
    int balance = 2 * __builtin_popcount(low) - 8;
    bool flip = bias && balance ? bias * balance > 0 : !use_xor;
    unsigned result = (flip << 9) | (use_xor << 8) | (low ^ (flip ? 255 : 0));
    bias += 2 * __builtin_popcount(result) - 10;
    return result;
}

static uint32_t color(unsigned i) {
    return i | (((i * 29) & 255) << 8) | ((255 - i) << 16);
}
static unsigned index_at(unsigned a) {
    return ((a >> 12) ^ (a >> 8) ^ a) & 255;
}

int main() try {
    Vnano_video v;
    v.pixel = v.clk = v.waiting = v.put = v.valid = v.loading = 0;
    v.preset = v.reset = 1;
    // Pixel/system ratio 36/25. The SDRAM model returns eight words in
    // order and inserts occasional 14-cycle waits for another owner.
    int phase = 0, beat = 0, sent = 0, frame = -1, x = 0, y = 0;
    unsigned address = 0, crc = ~0u, previous = 0;
    int bias[3] = {};
    bool last_vs = false;
    for (int cycle = 0; cycle < 5800000; ++cycle) {
        v.preset = v.reset = cycle < 100;
        v.pixel = 0;
        v.eval();
        phase += 25;
        if (phase >= 36) {
            phase -= 36;
            v.clk = 0;
            v.put = v.valid = 0;
            v.eval();
            if (v.ready && !v.reset && sent < 257) {
                v.put = 1;
                v.mode_write = sent == 256;
                v.payload = sent < 256 ? (sent << 24) | color(sent) : (768 << 6) | 32;
                ++sent;
            }
            if (beat) {
                if (beat <= 8) {
                    v.valid = 1;
                    v.word = 0;
                    for (unsigned i = 0; i < 4; ++i) v.word |= index_at(address++) << (8*i);
                }
                --beat;
            } else if (v.fetch && !(frame == 2 && y >= 300 && y < 305)) {
                require(v.line >= 0x18000 && v.line < 0x20000, "outside VRAM");
                address = (v.line - 0x18000) << 5;
                beat = !v.urgent && (address & 32) ? 27 : 13;
            }
            v.clk = 1;
            v.eval();
        }
        v.pixel = 1;
        v.eval();
        if (v.preset) continue;
        bool blank = v.red == 0x354 && v.green == 0x354;
        bool vs = blank && (v.blue == 0x354 || v.blue == 0xab);
        if (vs && !last_vs) {
            if (frame >= 0) require(x == 0 && y == 771, "vertical period");
            ++frame;
            y = 771;
            x = 0;
            previous = ~crc;
            crc = ~0u;
        }
        last_vs = vs;
        if (frame < 0) continue;
        if (x == 64 && y == 771 && frame >= 2) {
            require(v.status[4] == 1024 * 768, "decoded pixel count");
            require(v.status[5] == (806u << 21 | 806 * 1344), "decoded raster");
            require(v.status[7] == unsigned(frame >= 3), "underrun count");
            if (frame >= 3) {
                unsigned pos = v.status[12];
                require(pos == v.status[13], "single underrun position");
                unsigned row = (pos >> 11) & 1023;
                require(row >= 300 && row < 305 && (pos & 2047) < 1024, "starved pixel");
            }
            if (frame != 3) require(v.status[3] == previous, "RGB checksum");
            if (frame == 4) {
                std::cout << "PASS XGA TMDS, 256 colors, CRC32, starvation and recovery\n";
                return 0;
            }
        }
        if (x >= 1024 || y >= 768) {
            unsigned control[] = {0x354, 0xab, 0x154, 0x2ab};
            int h = x < 1048 || x >= 1184, vertical = y < 771 || y >= 777;
            require(blank && v.blue == control[2*vertical+h], "TMDS sync");
            for (auto &b : bias) b=0;
        } else if (frame != 2) {
            unsigned c = color(index_at(y * 1024 + x));
            unsigned wire[] = {v.red, v.green, v.blue};
            for (int i = 0; i < 3; ++i) {
                require(wire[i] == encode(c & 255, bias[i]), "TMDS data");
                crc ^= c & 255;
                for (int j=0; j<8; ++j) crc = (crc >> 1) ^ ((crc & 1) ? 0xedb88320u : 0);
                c >>= 8;
            }
        }
        if (++x == 1344) {
            x = 0;
            y = (y+1) % 806;
        }
    }
    throw std::runtime_error("no complete video");
} catch (const std::exception &e) {
    std::cerr << e.what() << '\n';
    return 1;
}
