//! Full-frame RGB565 scanout and PS/2 input for the OSPTEK NestStation.
use super::alloc::{boxed::Box, vec::Vec};
use super::host;
use r86::{
    devices::{PcVga, Ps2ButtonState, Ps2Key, RenderMode, TextSnapshot, vga::RowDecoder},
    machine::Machine,
};

#[path = "../../src/frontend/handheld/vgafont.rs"]
mod font;

const SIDE: usize = 480;
const LIVE_FRAME_US: u32 = 66_667;
const FIXED_FRAME_US: u32 = 100_000;
const INPUT_US: u32 = 10_000;

pub(super) struct Panel {
    frame_time: u32,
    input_time: u32,
    keys: u8,
    snapshot: *mut Snapshot,
}

impl Default for Panel {
    fn default() -> Self {
        let snapshot = Box::new(Snapshot {
            pixels: Vec::new(),
            mode: Picture::Blank,
            buttons: None,
        });
        // Keep the snapshot at one address for the lifetime of the board.
        // Only the emulator core allocates or drops its buffers.
        Self {
            frame_time: 0,
            input_time: 0,
            keys: 0,
            snapshot: Box::into_raw(snapshot),
        }
    }
}

impl Panel {
    pub(super) fn poll(&mut self, machine: &mut Machine, live: bool) {
        let now = (host().micros)();
        if live && now.wrapping_sub(self.input_time) >= INPUT_US {
            self.input_time = now;
            self.input(machine, (host().input)());
        }
        let period = if live { LIVE_FRAME_US } else { FIXED_FRAME_US };
        if now.wrapping_sub(self.frame_time) < period {
            return;
        }
        if !(host().ready)() {
            return;
        }
        self.frame_time = now;
        // SAFETY: ready acquires the previous job's completion. The next
        // worker can read this snapshot only after submit releases it.
        let frame = unsafe { &mut *self.snapshot };
        frame.capture(machine.vga(), live.then_some(self.keys));
        (host().submit)(self.snapshot.cast(), draw);
    }

    fn input(&mut self, machine: &mut Machine, state: u32) {
        let keys = state as u8;
        let changed = keys ^ self.keys;
        // SW3 holds Ctrl+Esc. Keep Esc pressed until both SW1 and SW3
        // have been released, like the two left mouse buttons below.
        if changed & keys & 4 != 0 {
            machine.inject_scancode_set2(&[0x14]);
        }
        for (mask, key) in [(5, Ps2Key::Escape), (2, Ps2Key::Tab), (32, Ps2Key::Enter)] {
            if (keys & mask != 0) != (self.keys & mask != 0) {
                machine.inject_key(key, keys & mask != 0);
            }
        }
        if changed & self.keys & 4 != 0 {
            machine.inject_scancode_set2(&[0xf0, 0x14]);
        }
        let dx = (state >> 8) as i8 as i16;
        let dy = (state >> 16) as i8 as i16;
        if dx != 0 || dy != 0 || changed & 0x58 != 0 {
            let buttons = Ps2ButtonState {
                left: keys & 0x48 != 0, // SW4 or press the stick
                right: keys & 0x10 != 0,
                middle: false,
            };
            machine.inject_mouse(dx, dy, buttons);
        }
        self.keys = keys;
    }
}

struct Snapshot {
    pixels: Vec<u8>,
    mode: Picture,
    buttons: Option<u8>,
}

enum Picture {
    Blank,
    Text(TextSnapshot),
    Graphics {
        width: usize,
        height: usize,
        pitch: usize,
        row_bytes: usize,
        decoder: RowDecoder,
    },
}

impl Snapshot {
    fn capture(&mut self, vga: &PcVga, buttons: Option<u8>) {
        let info = vga.mode_info();
        self.buttons = buttons;
        self.mode = if let Some(rows) = vga.graphics_rows() {
            let (bytes, pitch, row_bytes) = rows.span(0..info.height);
            // The 640x480 planar desktop needs only 150 KiB. Leave the
            // rest of the heap available for the VM and RAM-run overlays.
            self.pixels.clear();
            self.pixels.reserve_exact(bytes.len());
            self.pixels.extend_from_slice(bytes);
            Picture::Graphics {
                width: usize::from(info.width),
                height: usize::from(info.height),
                pitch,
                row_bytes,
                decoder: rows.decoder,
            }
        } else if info.mode == RenderMode::Text {
            Picture::Text(vga.text_snapshot())
        } else {
            Picture::Blank
        };
    }
}

// Core 0 only. The firmware allocator belongs to core 1.
extern "C" fn draw(data: *const (), pixels: *mut u16) {
    // SAFETY: the loader holds the submitted snapshot until this draw and
    // the flip complete. Only this task writes the retired DPI buffer.
    let snapshot = unsafe { &*data.cast::<Snapshot>() };
    let out = unsafe { core::slice::from_raw_parts_mut(pixels, SIDE * SIDE) };
    let Picture::Graphics {
        width: w,
        height: h,
        pitch,
        row_bytes,
        ref decoder,
    } = snapshot.mode
    else {
        out.fill(0);
        if let Picture::Text(ref screen) = snapshot.mode {
            text(screen, out);
        }
        return;
    };
    let bytes = &snapshot.pixels;
    // The VGA CRTC can address 256 columns of eight pixels.
    const MAX_WIDTH: usize = 2048;
    if w == 0 || h == 0 || w > MAX_WIDTH {
        out.fill(0);
        return;
    }
    let width = (w * SIDE / w.max(h)).max(1);
    let height = (h * SIDE / w.max(h)).max(1);
    let (left, top) = ((SIDE - width) / 2, (SIDE - height) / 2);
    out[..top * SIDE].fill(0);
    out[(top + height) * SIDE..].fill(0);
    let dest = &mut out[top * SIDE..(top + height) * SIDE];
    let read = |y: usize, row: &mut [u16]| {
        let src = bytes.get(y * pitch..).unwrap_or_default();
        decoder.rgb565(&src[..row_bytes.min(src.len())], row);
    };
    if w == 640 && h <= 640 && h % 4 == 0 {
        reduce_640(read, dest);
    } else {
        let mut row = [0u16; MAX_WIDTH];
        let mut map = [0u16; SIDE];
        for (x, src) in map[..width].iter_mut().enumerate() {
            *src = ((2 * x + 1) * w / (2 * width)) as u16;
        }
        for (y, dest) in dest.chunks_exact_mut(SIDE).enumerate() {
            read((2 * y + 1) * h / (2 * height), &mut row[..w]);
            dest[..left].fill(0);
            dest[left + width..].fill(0);
            for (pixel, &src) in dest[left..left + width].iter_mut().zip(&map) {
                *pixel = row[usize::from(src)];
            }
        }
    }
    if top >= 60 {
        if let Some(keys) = snapshot.buttons {
            controls(out, keys);
        }
    }
}

// Average four source pixels into three with weights 3:1, 2:2 and 1:3
// on each axis. This keeps single-pixel strokes in 640x480 Windows text.
fn reduce_640(read: impl Fn(usize, &mut [u16]), out: &mut [u16]) {
    // Separate RGB565 components far enough to accumulate 16 samples.
    const MASK: u32 = 0x07e0_f81f;
    let wide = |p: u16| u32::from(p) * 0x10001 & MASK;
    let pack = |sum: u32| {
        let v = ((sum + 0x0100_4008) >> 4) & MASK;
        (v | (v >> 16)) as u16
    };
    let horizontal = |[a, b, c, d]: [u16; 4]| {
        let (a, b, c, d) = (wide(a), wide(b), wide(c), wide(d));
        [3 * a + b, 2 * (b + c), c + 3 * d]
    };
    let mut row = [0u16; 640];
    let mut previous = [[0u32; 3]; SIDE / 3];
    for (block, band) in out.chunks_exact_mut(3 * SIDE).enumerate() {
        read(block * 4, &mut row);
        for (old, &src) in previous.iter_mut().zip(row.as_chunks::<4>().0) {
            *old = horizontal(src);
        }
        for (y, line) in band.chunks_exact_mut(SIDE).enumerate() {
            read(block * 4 + y + 1, &mut row);
            let weight = y as u32 + 1;
            let groups = line
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(row.as_chunks::<4>().0);
            for ((dest, &src), old) in groups.zip(&mut previous) {
                let next = horizontal(src);
                for i in 0..3 {
                    dest[i] = pack((4 - weight) * old[i] + weight * next[i]);
                }
                *old = next;
            }
        }
    }
}

// Fit the BIOS's 80 columns without a full-sized RGBA buffer.
fn text(snapshot: &TextSnapshot, out: &mut [u16]) {
    const COLORS: [u16; 16] = [
        0x0000, 0x0015, 0x0540, 0x0555, 0xa800, 0xa815, 0xaaa0, 0xad55, 0x52aa, 0x52bf, 0x57ea,
        0x57ff, 0xfaaa, 0xfabf, 0xffea, 0xffff,
    ];
    let cols = usize::from(snapshot.cols);
    if cols == 0 {
        return;
    }
    let scale = if snapshot.rows > 25 { 1 } else { 2 };
    for (y, cells) in snapshot.raw_cells.chunks(cols).take(50 / scale).enumerate() {
        for (x, &[ch, attr]) in cells.iter().take(80).enumerate() {
            let fg = COLORS[attr as usize & 15];
            let bg = COLORS[(attr >> 4) as usize & 7];
            let cursor = snapshot.cursor == Some((x as u16, y as u16));
            for (line, &bits) in font::FONT8[ch as usize].iter().enumerate() {
                let mut pos = (40 + (y * 8 + line) * scale) * SIDE + x * 6;
                for _ in 0..scale {
                    for (px, bit) in [7, 6, 5, 3, 2, 1].into_iter().enumerate() {
                        out[pos + px] = if bits & (1 << bit) != 0 || cursor && line == 7 {
                            fg
                        } else {
                            bg
                        };
                    }
                    pos += SIDE;
                }
            }
        }
    }
}

fn controls(out: &mut [u16], keys: u8) {
    // The two rows on the keypad fit in the lower margin of a 4:3 picture.
    for (i, label) in ["Esc", "Tab", "Start", "Left click", "Right click", "Enter"]
        .iter()
        .enumerate()
    {
        let x = i % 3 * 160 + 80 - label.len() * 4;
        let y = 427 + i / 3 * 24;
        let color = if keys & (1 << i) != 0 { 0x07ff } else { 0xad55 };
        for (j, ch) in label.bytes().enumerate() {
            for (k, &bits) in font::FONT16[(ch - 32) as usize].iter().enumerate() {
                let pos = (y + k) * SIDE + x + j * 8;
                for bit in 0..8 {
                    if bits & (128 >> bit) != 0 {
                        out[pos + bit] = color;
                    }
                }
            }
        }
    }
}
