// Firmware on core + caches + burst RAM or the Console SDRAM path. PC windows
// carry checked native I/O words. After stopping, dirty cache lines are
// written back (sync) so the RAM hashes are comparable with the ISS.
// In the synthetic model RAM_LATENCY clocks precede acceptance and each
// 32-bit transfer takes BEAT clocks. The native device waits one clock on
// every word in either model. No media latency is modelled.
#include "Vr86_system.h"
#ifdef R86_TANG_SDRAM
#include "Vr86_system___024root.h"
#endif
#include "verilated.h"
#include <cstdint>
#include <fstream>
#include <iomanip>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>
#ifdef R86_VIDEO_BOX
#include "video_box.h"
#endif

static void load(std::vector<uint8_t>& ram, const std::string& name, size_t address) {
    std::ifstream in(name, std::ios::binary | std::ios::ate);
    if (!in) throw std::runtime_error("cannot open " + name);
    auto size = in.tellg();
    in.seekg(0);
    if (size < 0 || address + size_t(size) > ram.size() ||
        !in.read(reinterpret_cast<char*>(ram.data() + address), size))
        throw std::runtime_error("cannot load " + name);
}
static uint32_t word(const std::vector<uint8_t>& ram, uint32_t a) {
    return uint32_t(ram[a]) | uint32_t(ram[a+1]) << 8 | uint32_t(ram[a+2]) << 16 | uint32_t(ram[a+3]) << 24;
}
// Two little-endian words per observed transaction, in retirement order.
// The tag is the aligned byte address with bit zero set on a write.
struct Device {
    std::ifstream input;
    uint32_t tag = 0, data = 0;
    uint64_t count = 0;
    bool available = false;
    void next() {
        uint8_t bytes[8];
        if (!input.read(reinterpret_cast<char*>(bytes), sizeof bytes)) {
            if (input.eof() && input.gcount() == 0) {
                available = false;
                return;
            }
            throw std::runtime_error("truncated device record");
        }
        tag = data = 0;
        for (int n = 0; n < 4; ++n) {
            tag |= uint32_t(bytes[n]) << (8*n);
            data |= uint32_t(bytes[4+n]) << (8*n);
        }
        available = true;
    }
    void check(const Vr86_system& sys) const {
        const unsigned strobes = (tag & 1) ? 15 : 0;
        if (!available || sys.io_dev_addr != (tag & ~1u) || sys.io_dev_wstrb != strobes ||
            (strobes && sys.io_dev_wdata != data))
            throw std::runtime_error("native device mismatch at word " + std::to_string(count));
    }
};
static uint64_t hash_bytes(const uint8_t* bytes, size_t len) {
    uint64_t hash = 0xcbf29ce484222325ULL;
    for (size_t n = 0; n < len; ++n) hash = (hash ^ bytes[n]) * 0x100000001b3ULL;
    return hash;
}
int main(int argc, char** argv) try {
    if (argc != 5 && argc != 10 && argc != 14)
        throw std::runtime_error("usage: system_machine_tb DIR LIMIT RAM_LATENCY BEAT [CONFIG HEAP VIDEO GUEST TOTAL [X Y WIDTH HEIGHT]]");
    const std::string dir = argv[1];
    const uint64_t limit = std::stoull(argv[2]);
    const bool window = argc >= 10;
    const size_t config = window ? std::stoul(argv[5]) : 0x00800000;
    const size_t heap = window ? std::stoul(argv[6]) : 0x02000000;
    const size_t video = window ? std::stoul(argv[7]) : 0x10000000;
    const size_t guest = window ? std::stoul(argv[8]) : 0x10000000;
    const size_t size = window ? std::stoul(argv[9]) : 512u << 20;
#ifdef R86_TANG_SDRAM
    constexpr unsigned latency = 0, beat = 0, reset_clocks = 14000;
    constexpr auto engine = "verilator-sdram";
    if (!window) throw std::runtime_error("Tang SDRAM requires a PC window");
#else
    const unsigned latency = std::stoul(argv[3]), beat = std::stoul(argv[4]);
    constexpr unsigned reset_clocks = 4;
    constexpr auto engine = "verilator-system";
    if (!beat) throw std::runtime_error("invalid beat period");
#endif
    if (size > 512u << 20 || config >= heap || heap > video || video > guest ||
        guest >= size || heap - config < 4096 || size - guest < (1u << 20))
        throw std::runtime_error("invalid memory layout");
    const size_t guest_bytes = window ? size - guest : 128u << 20;
    std::vector<uint8_t> ram(size, 0);
    Device device;
    if (window) {
        load(ram, dir + "/window.ram", 0);
        if (word(ram, config + 16) != guest_bytes)
            throw std::runtime_error("guest span disagrees with PC loader");
        device.input.open(dir + "/window.io", std::ios::binary);
        if (!device.input) throw std::runtime_error("missing native device stream");
        device.next();
    } else {
        load(ram, dir + "/firmware.bin", 0x1000);
        load(ram, dir + "/guest.ram", guest);
        load(ram, dir + "/config.bin", config);
    }
    if (argc == 14) {
#ifdef R86_VIDEO_BOX
        screen.start(ram, video, guest, argv + 10);
#else
        throw std::runtime_error("rebuild the system testbench with --video-box");
#endif
    }
    VerilatedContext context;
    context.threads(1);
    Vr86_system sys(&context);
    sys.io_dev_ready = !window; sys.io_dev_error = !window; sys.io_dev_rdata = 0;
#ifdef R86_TANG_SDRAM
    auto& sdram = sys.rootp->tang_window__DOT__ram;
    constexpr auto width = sizeof(sdram[0]);
    if (size > sizeof(sdram)) throw std::runtime_error("PC window exceeds board SDRAM");
    for (size_t i = 0; i < size; i += width) {
        uint32_t v = 0;
        for (size_t n = 0; n < width; ++n) v |= uint32_t(ram[i + n]) << (n * 8);
        sdram[i / width] = v;
    }
#else
    sys.io_ram_req_ready = 0; sys.io_ram_w_ready = 0; sys.io_ram_rsp_valid = 0;
#endif
    sys.io_sync = 0;
    sys.reset = 1;
    for (unsigned n = 0; n < reset_clocks; ++n) { sys.clock = 0; sys.eval(); sys.clock = 1; sys.eval(); }
    sys.reset = 0;
    uint64_t cycles = 0, retired = 0, fills = 0, writebacks = 0, run_cycles = 0;
    // Count only work up to the terminal trap. The diagnostic drain is separate.
    uint64_t region[4] = {}, drain = 0, read_words = 0, write_words = 0;
    // Clocks in which each bit of io_events was set; see Core.scala.
    uint64_t events[16] = {};
#ifndef R86_TANG_SDRAM
    // 0 idle, 1 waiting to accept, 2 read beats, 3 write beats, 4 write response.
    int phase = 0;
    unsigned wait = 0;
#endif
    unsigned beats = 0;
    uint32_t address = 0;
    bool synced = false;
    while (cycles < limit && !synced) {
        sys.clock = 0; sys.eval();
        const bool device_request = window && sys.io_dev_valid;
        if (window && sys.io_dev_ready && !device_request)
            throw std::runtime_error("device request withdrawn before ready");
        if (device_request) {
            device.check(sys);
            if (sys.io_dev_ready) {
                ++device.count;
                device.next();
            }
        }
        const bool req_fire = sys.io_ram_req_valid && sys.io_ram_req_ready;
        if (req_fire) {
            address = sys.io_ram_req_bits_address;
            beats = sys.io_ram_req_bits_beats + 1u;
            if (address % 4 || uint64_t(address) + 4 * beats > size)
                throw std::runtime_error("burst outside installed RAM at " + std::to_string(address));
            if (sys.io_sync) {
                ++drain;
            } else if (sys.io_ram_req_bits_write) {
                ++writebacks;
                write_words += beats;
            } else {
                ++fills;
                read_words += beats;
                ++region[address < heap ? 0 : address < video ? 1 : address < guest ? 2 : 3];
            }
        }
#ifndef R86_TANG_SDRAM
        const bool request = sys.io_ram_req_valid;
        if (req_fire) {
            phase = sys.io_ram_req_bits_write ? 3 : 2;
            wait = beat - 1;
        }
        if (sys.io_ram_w_valid && sys.io_ram_w_ready) {
            for (unsigned n = 0; n < 4; ++n)
                if (sys.io_ram_w_bits_strobes & (1u << n)) ram[address+n] = uint8_t(sys.io_ram_w_bits_data >> (8*n));
            address += 4;
            wait = beat - 1;
            if (--beats == 0) phase = 4;
        }
#endif
        if (sys.io_retire_valid) ++retired;
        if (!sys.io_sync)
            for (unsigned n = 0, e = sys.io_events; e; ++n, e >>= 1) events[n] += e & 1;
        if (sys.io_synced) synced = true;
        sys.clock = 1; sys.eval();
        ++cycles;
        if (window) {
            sys.io_dev_ready = device_request && !sys.io_dev_ready;
            sys.io_dev_rdata = device.data;
        }
        if (!sys.io_trap) run_cycles = cycles;
        else if (!sys.io_sync) {
#ifdef R86_VIDEO_BOX
            if (!screen.pixels.empty())
                screen.before_sync.assign(ram.begin() + video, ram.begin() + video + VideoBox::bytes);
#endif
            sys.io_sync = 1;
        }
#ifndef R86_TANG_SDRAM
        sys.io_ram_req_ready = 0; sys.io_ram_w_ready = 0; sys.io_ram_rsp_valid = 0;
        if (phase == 0 && request && !req_fire) { phase = 1; wait = latency; }
        if (phase == 1) {
            if (wait) --wait; else sys.io_ram_req_ready = 1;
        } else if ((phase == 2 || phase == 3) && wait) {
            --wait;
        } else if (phase == 2) {
            wait = beat - 1;
            sys.io_ram_rsp_valid = 1;
            sys.io_ram_rsp_bits_error = 0;
            sys.io_ram_rsp_bits_data = word(ram, address);
            sys.io_ram_rsp_bits_last = beats == 1;
            address += 4;
            if (--beats == 0) phase = 0;
        } else if (phase == 3) {
            sys.io_ram_w_ready = 1;
        } else if (phase == 4) {
            sys.io_ram_rsp_valid = 1; sys.io_ram_rsp_bits_error = 0; sys.io_ram_rsp_bits_last = 1;
            phase = 0;
        }
#endif
    }
#ifdef R86_TANG_SDRAM
    for (size_t i = 0; i < size; i += width)
        for (size_t n = 0; n < width; ++n)
            ram[i + n] = uint8_t(sdram[i / width] >> (n * 8));
#endif
    if (device.available) throw std::runtime_error("unconsumed native I/O after " + std::to_string(device.count) + " words");
    const uint64_t steps = uint64_t(word(ram, config+0x44)) | uint64_t(word(ram, config+0x48)) << 32;
    std::cout << "{";
#ifdef R86_VIDEO_BOX
    if (!screen.pixels.empty()) {
        screen.report(ram);
        std::cout << "\"frame_fnv64\":\"" << std::hex << std::setw(16) << std::setfill('0')
                  << hash_bytes(screen.pixels.data(), screen.pixels.size()) << std::dec << "\",";
    }
#endif
    std::cout << "\"engine\":\"" << engine << "\",\"ram_latency\":" << latency
              << ",\"ram_beat\":" << beat << ",\"native_bytes\":" << size << ",\"cycles\":" << run_cycles
              << ",\"read_words\":" << read_words << ",\"write_words\":" << write_words
              << ",\"sync_bursts\":" << drain
              << ",\"retired_native\":" << retired << ",\"x86_steps\":" << steps
              << ",\"line_fills\":" << fills << ",\"fills_firmware\":" << region[0]
              << ",\"fills_heap_stack\":" << region[1] << ",\"fills_video\":" << region[2] << ",\"fills_guest\":" << region[3] << ",\"write_backs\":" << writebacks
              << ",\"events\":[" << events[0];
    for (int n = 1; n < 16; ++n) std::cout << "," << events[n];
    std::cout << "],\"io_words\":" << device.count << ",\"pc\":" << sys.io_trap_pc << ",\"trap\":" << unsigned(sys.io_trap) << ",\"trap_cause\":" << unsigned(sys.io_trap_cause)
              << ",\"synced\":" << (synced ? "true" : "false") << ",\"ram_fnv64\":\"" << std::hex
              << std::setw(16) << std::setfill('0') << hash_bytes(ram.data(), ram.size())
              << "\",\"guest_ram_fnv64\":\"" << std::setw(16) << hash_bytes(ram.data() + guest, guest_bytes)
              << "\"}" << std::dec << std::endl;
    sys.final();
    return 0;
} catch (const std::exception& e) {
    std::cerr << e.what() << '\n'; return 1;
}
