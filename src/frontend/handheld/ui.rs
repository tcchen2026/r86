//! A small RGB565 canvas, bitmap text and list widgets for handheld screens
//! (designed at 320x170, the CardputerZero LCD). No platform dependencies.
use super::vgafont::{FONT8, FONT16};

pub const fn rgb(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

pub const BLACK: u16 = rgb(0, 0, 0);
pub const BG: u16 = rgb(18, 22, 30);
pub const PANEL: u16 = rgb(32, 38, 50);
pub const TEXT: u16 = rgb(232, 234, 240);
pub const MUTED: u16 = rgb(140, 150, 166);
pub const ACCENT: u16 = rgb(52, 120, 246);
pub const GOOD: u16 = rgb(90, 200, 130);
pub const BAD: u16 = rgb(255, 100, 100);

/// The VGA ROM fonts: Small is 8x8 pixels, Normal 8x16.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Font {
    Small,
    Normal,
}

impl Font {
    pub fn width(self, text: &str) -> i32 {
        text.chars().count() as i32 * 8
    }
    pub fn height(self) -> i32 {
        match self {
            Font::Small => 8,
            Font::Normal => 16,
        }
    }
}

/// Keys after platform mapping. Letters arrive as `Char`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Enter,
    Back,
    Backspace,
    Char(char),
}

#[derive(Clone, Copy)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub struct Canvas {
    /// Geometry in square layout pixels. Wide 3DS samples are half as wide.
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u16>,
    horizontal_samples: i32,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Self {
        Self::with_horizontal_samples(width, height, 1)
    }

    pub fn with_horizontal_samples(width: i32, height: i32, horizontal_samples: i32) -> Self {
        assert!(matches!(horizontal_samples, 1 | 2));
        Self {
            width,
            height,
            pixels: vec![BLACK; (width * height * horizontal_samples) as usize],
            horizontal_samples,
        }
    }

    pub(super) fn columns(&self) -> i32 {
        self.width * self.horizontal_samples
    }

    pub fn fill(&mut self, color: u16) {
        self.pixels.fill(color);
    }

    pub fn pixel(&mut self, x: i32, y: i32, color: u16) {
        if (0..self.width).contains(&x) && (0..self.height).contains(&y) {
            let start = ((y * self.width + x) * self.horizontal_samples) as usize;
            self.pixels[start..start + self.horizontal_samples as usize].fill(color);
        }
    }

    pub fn rect(&mut self, r: Rect, color: u16) {
        let x0 = r.x.clamp(0, self.width) * self.horizontal_samples;
        let x1 = (r.x + r.w).clamp(0, self.width) * self.horizontal_samples;
        let columns = self.columns();
        for y in r.y.max(0)..(r.y + r.h).min(self.height) {
            let row = y * columns;
            self.pixels[(row + x0) as usize..(row + x1.max(x0)) as usize].fill(color);
        }
    }

    /// Halve brightness, for overlays drawn on top of the guest display.
    pub fn dim(&mut self, r: Rect) {
        let x0 = r.x.clamp(0, self.width) * self.horizontal_samples;
        let x1 = (r.x + r.w).clamp(0, self.width) * self.horizontal_samples;
        let columns = self.columns();
        for y in r.y.max(0)..(r.y + r.h).min(self.height) {
            let row = y * columns;
            for p in &mut self.pixels[(row + x0) as usize..(row + x1.max(x0)) as usize] {
                *p = (*p >> 1) & 0x7bef;
            }
        }
    }

    /// Draw printable ASCII; other characters print as '?'. Returns the end x.
    pub fn text(&mut self, x: i32, y: i32, text: &str, color: u16, font: Font) -> i32 {
        let mut cx = x;
        for ch in text.chars() {
            let code = match ch {
                ' '..='~' => ch as usize,
                _ => usize::from(b'?'),
            };
            let glyph: &[u8] = match font {
                Font::Small => &FONT8[code],
                Font::Normal => &FONT16[code - 0x20],
            };
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..8 {
                    if bits << col & 0x80 != 0 {
                        self.pixel(cx + col, y + row as i32, color);
                    }
                }
            }
            cx += 8;
        }
        cx
    }

    /// Fit in square layout coordinates, then round once at framebuffer
    /// precision. The handheld view caps enlargement at 2x.
    pub fn blit_aspect_rgba(&mut self, rgba: &[u8], stride: usize, from: Rect) {
        if let Some(to) = self.aspect_rect(from) {
            self.blit_samples(to, rgba, stride, from);
        }
    }

    pub(super) fn aspect_rect(&self, from: Rect) -> Option<Rect> {
        if from.w <= 0 || from.h <= 0 || self.width <= 0 || self.height <= 0 {
            return None;
        }
        let (w, h) = (i64::from(from.w), i64::from(from.h));
        let (num, den) = if i64::from(self.width) * h <= i64::from(self.height) * w {
            (i64::from(self.width), w)
        } else {
            (i64::from(self.height), h)
        };
        let num = num.min(2 * den);
        let dw = ((w * i64::from(self.horizontal_samples) * num / den) as i32).max(1);
        let dh = ((h * num / den) as i32).max(1);
        Some(Rect {
            x: (self.columns() - dw) / 2,
            y: (self.height - dh) / 2,
            w: dw,
            h: dh,
        })
    }

    /// Draw a guest RGBA rectangle into a logical destination rectangle.
    pub fn blit_rgba(&mut self, to: Rect, rgba: &[u8], stride: usize, from: Rect) {
        self.blit_samples(
            Rect {
                x: to.x * self.horizontal_samples,
                w: to.w * self.horizontal_samples,
                ..to
            },
            rgba,
            stride,
            from,
        );
    }

    /// For a 1:1 column, 2:1 row fit, either source row changes the paired output.
    #[cfg(any(target_os = "horizon", test))]
    pub(super) fn blit_paired_rows(
        &mut self,
        to: Rect,
        rgba: &[u8],
        rows: std::ops::Range<usize>,
    ) -> std::ops::Range<usize> {
        if rows.is_empty() {
            return 0..0;
        }
        let first = rows.start / 2;
        let end = rows.end.div_ceil(2);
        let band = Rect {
            y: to.y + first as i32,
            h: (end - first) as i32,
            ..to
        };
        self.blit_samples(
            band,
            rgba,
            to.w as usize,
            Rect {
                x: 0,
                y: (2 * first) as i32,
                w: to.w,
                h: 2 * band.h,
            },
        );
        band.y as usize..(band.y + band.h) as usize
    }

    fn blit_samples(&mut self, to: Rect, rgba: &[u8], stride: usize, from: Rect) {
        if to.w <= 0 || to.h <= 0 || from.w <= 0 || from.h <= 0 {
            return;
        }
        if from.w == 2 * to.w && from.h == 2 * to.h {
            self.blit_half_rgba(to, rgba, stride, from);
            return;
        }
        if self.horizontal_samples == 2 {
            self.blit_wide_rgba(to, rgba, stride, from);
            return;
        }
        // Below a 2:1 reduction, averaging only blurs (320x200 games on the
        // 170-line panel); sample one pixel per span instead. Larger
        // reductions average the whole span so thin lines do not vanish.
        let sharp = from.w < 2 * to.w && from.h < 2 * to.h;
        let span = |i: i32, n: i32, start: i32, len: i32| {
            let a = start + (i64::from(i) * i64::from(len) / i64::from(n)) as i32;
            let b = start + (i64::from(i + 1) * i64::from(len) / i64::from(n)) as i32;
            let (a, b) = (a as usize, b.max(a + 1) as usize);
            if sharp {
                let mid = (a + b) / 2;
                (mid, mid + 1)
            } else {
                (a, b)
            }
        };
        let columns: Vec<(usize, usize)> =
            (0..to.w).map(|x| span(x, to.w, from.x, from.w)).collect();
        for y in 0..to.h {
            let dy = to.y + y;
            if dy < 0 || dy >= self.height {
                continue;
            }
            let (y0, y1) = span(y, to.h, from.y, from.h);
            for (x, &(x0, x1)) in columns.iter().enumerate() {
                let dx = to.x + x as i32;
                if dx < 0 || dx >= self.width {
                    continue;
                }
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for sy in y0..y1 {
                    let row = &rgba[(sy * stride + x0) * 4..(sy * stride + x1) * 4];
                    for p in row.chunks_exact(4) {
                        r += u32::from(p[0]);
                        g += u32::from(p[1]);
                        b += u32::from(p[2]);
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                self.pixels[(dy * self.width + dx) as usize] =
                    rgb((r / n) as u8, (g / n) as u8, (b / n) as u8);
            }
        }
    }

    /// Two source rows contribute one pair of RGBA pixels each per output pixel.
    fn blit_half_rgba(&mut self, to: Rect, rgba: &[u8], stride: usize, from: Rect) {
        let columns = self.columns();
        let left = to.x.max(0);
        let right = (to.x + to.w).min(columns);
        if left >= right {
            return;
        }
        let width = (right - left) as usize;
        let sx = (from.x + 2 * (left - to.x)) as usize;
        for dy in to.y.max(0)..(to.y + to.h).min(self.height) {
            let sy = (from.y + 2 * (dy - to.y)) as usize;
            let top = (sy * stride + sx) * 4;
            let bottom = top + stride * 4;
            let (upper, _) = rgba[top..top + width * 8].as_chunks::<8>();
            let (lower, _) = rgba[bottom..bottom + width * 8].as_chunks::<8>();
            let dst = (dy * columns + left) as usize;
            for ((pixel, a), b) in self.pixels[dst..dst + width]
                .iter_mut()
                .zip(upper)
                .zip(lower)
            {
                let mean = |i: usize| {
                    ((u32::from(a[i])
                        + u32::from(a[i + 4])
                        + u32::from(b[i])
                        + u32::from(b[i + 4]))
                        >> 2) as u8
                };
                *pixel = rgb(mean(0), mean(1), mean(2));
            }
        }
    }

    fn blit_wide_rgba(&mut self, to: Rect, rgba: &[u8], stride: usize, from: Rect) {
        let columns = self.columns();
        let left = to.x.max(0);
        let right = (to.x + to.w).min(columns);
        if left >= right {
            return;
        }
        let rows = to.y.max(0)..(to.y + to.h).min(self.height);
        if from.w == to.w && from.h == 2 * to.h {
            // 640x480 VGA fits as 640x240 samples. Average paired rows
            // channel by channel and retain each original column.
            let width = (right - left) as usize;
            let sx = (from.x + left - to.x) as usize;
            for dy in rows {
                let sy = (from.y + 2 * (dy - to.y)) as usize;
                let top = (sy * stride + sx) * 4;
                let bottom = top + stride * 4;
                let (a, _) = rgba[top..top + width * 4].as_chunks::<4>();
                let (b, _) = rgba[bottom..bottom + width * 4].as_chunks::<4>();
                let start = (dy * columns + left) as usize;
                for ((out, &a), &b) in self.pixels[start..start + width].iter_mut().zip(a).zip(b) {
                    let (a, b) = (u32::from_le_bytes(a), u32::from_le_bytes(b));
                    // Rounded byte averages with no carry between channels.
                    let mean = (a | b) - (((a ^ b) & 0xfefe_fefe) >> 1);
                    *out = rgb(mean as u8, (mean >> 8) as u8, (mean >> 16) as u8);
                }
            }
            return;
        }
        let x_filter = AxisFilter::new(from.x, from.w, to.w);
        let y_filter = AxisFilter::new(from.y, from.h, to.h);
        for dy in rows {
            let ys = y_filter.at(dy - to.y);
            for dx in left..right {
                let xs = x_filter.at(dx - to.x);
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for &(sy, wy) in ys {
                    let row = sy * stride;
                    for &(sx, wx) in xs {
                        let p = (row + sx) * 4;
                        let weight = wx * wy;
                        r += u32::from(rgba[p]) * weight;
                        g += u32::from(rgba[p + 1]) * weight;
                        b += u32::from(rgba[p + 2]) * weight;
                    }
                }
                let channel = |v: u32| ((v + 0x8000) >> 16) as u8;
                self.pixels[(dy * columns + dx) as usize] = rgb(channel(r), channel(g), channel(b));
            }
        }
    }

    pub fn text_centered(&mut self, y: i32, text: &str, color: u16, font: Font) {
        let x = (self.width - font.width(text)) / 2;
        self.text(x, y, text, color, font);
    }

    /// Word-wrap `text` into `area`; returns the y below the last line.
    pub fn paragraph(&mut self, area: Rect, text: &str, color: u16, font: Font) -> i32 {
        let columns = (area.w / font.width("m")).max(1) as usize;
        let mut y = area.y;
        for line in wrap(text, columns) {
            if y + font.height() > area.y + area.h {
                break;
            }
            self.text(area.x, y, &line, color, font);
            y += font.height() + 2;
        }
        y
    }
}

/// Source coverage for each destination sample on one axis. Shrinking weights
/// source pixels by overlap. Enlargement samples the nearest source center.
struct AxisFilter {
    offsets: Vec<usize>,
    taps: Vec<(usize, u32)>,
}

impl AxisFilter {
    fn new(start: i32, len: i32, count: i32) -> Self {
        let (start, len, count) = (start as usize, len as usize, count as usize);
        let mut offsets = Vec::with_capacity(count + 1);
        let mut taps = Vec::with_capacity(if len > count { len + count } else { count });
        for i in 0..count {
            offsets.push(taps.len());
            if len <= count {
                taps.push((start + (2 * i + 1) * len / (2 * count), 256));
            } else {
                let begin = i * len;
                let end = begin + len;
                let mut previous = 0;
                for src in begin / count..end.div_ceil(count) {
                    // Round cumulative coverage so every footprint sums to 256.
                    let covered = ((src + 1) * count).min(end) - begin;
                    let weight = ((covered * 256 + len / 2) / len) as u32;
                    taps.push((start + src, weight - previous));
                    previous = weight;
                }
            }
        }
        offsets.push(taps.len());
        Self { offsets, taps }
    }

    fn at(&self, dest: i32) -> &[(usize, u32)] {
        let i = dest as usize;
        &self.taps[self.offsets[i]..self.offsets[i + 1]]
    }
}

pub fn wrap(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let mut word = word.to_string();
            while word.chars().count() > columns {
                let head: String = word.chars().take(columns).collect();
                word = word.chars().skip(columns).collect();
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                }
                lines.push(head);
            }
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > columns {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(&word);
        }
        lines.push(line);
    }
    lines
}

/// Shorten `text` to at most `columns` characters, marking the cut with '~'.
pub fn clip(text: &str, columns: usize) -> String {
    if text.chars().count() <= columns {
        return text.to_string();
    }
    let mut out: String = text.chars().take(columns.saturating_sub(1)).collect();
    out.push('~');
    out
}

pub const HEADER_H: i32 = 20;
pub const FOOTER_H: i32 = 14;
const ROW_H: i32 = 18;

/// Title bar with an optional right-aligned note (e.g. "Step 2 of 6").
pub fn header(c: &mut Canvas, title: &str, note: &str) {
    c.rect(
        Rect {
            x: 0,
            y: 0,
            w: c.width,
            h: HEADER_H,
        },
        PANEL,
    );
    let note_w = Font::Small.width(note);
    let columns = ((c.width - 16 - note_w) / 8).max(1) as usize;
    c.text(6, 2, &clip(title, columns), TEXT, Font::Normal);
    c.text(c.width - note_w - 6, 6, note, MUTED, Font::Small);
}

pub fn footer(c: &mut Canvas, hint: &str) {
    let y = c.height - FOOTER_H;
    c.rect(
        Rect {
            x: 0,
            y,
            w: c.width,
            h: FOOTER_H,
        },
        PANEL,
    );
    c.text(
        6,
        y + 3,
        &clip(hint, (c.width / 8 - 1) as usize),
        MUTED,
        Font::Small,
    );
}

pub fn body(c: &Canvas) -> Rect {
    Rect {
        x: 0,
        y: HEADER_H,
        w: c.width,
        h: c.height - HEADER_H - FOOTER_H,
    }
}

#[derive(Clone)]
pub struct Item {
    pub label: String,
    pub detail: String,
    pub color: u16,
}

impl Item {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            detail: String::new(),
            color: TEXT,
        }
    }
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
    pub fn color(mut self, color: u16) -> Self {
        self.color = color;
        self
    }
}

/// A scrolling single-choice list. F/X and the arrow keys move, as in the
/// CardputerZero launcher.
pub struct Menu {
    pub items: Vec<Item>,
    pub selected: usize,
    top: usize,
}

impl Menu {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            selected: 0,
            top: 0,
        }
    }

    pub fn select(mut self, index: usize) -> Self {
        self.selected = index.min(self.items.len().saturating_sub(1));
        self
    }

    /// Handle movement keys; returns false for keys the caller should handle.
    pub fn key(&mut self, key: UiKey) -> bool {
        let last = self.items.len().saturating_sub(1);
        self.selected = match key {
            UiKey::Up | UiKey::Char('f') => self.selected.checked_sub(1).unwrap_or(last),
            UiKey::Down | UiKey::Char('x') => {
                if self.selected >= last {
                    0
                } else {
                    self.selected + 1
                }
            }
            UiKey::PageUp => self.selected.saturating_sub(5),
            UiKey::PageDown => (self.selected + 5).min(last),
            _ => return false,
        };
        true
    }

    pub fn draw(&mut self, c: &mut Canvas, area: Rect) {
        let rows = (area.h / ROW_H).max(1) as usize;
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + rows {
            self.top = self.selected + 1 - rows;
        }
        let y0 = area.y + (area.h - rows as i32 * ROW_H) / 2;
        for (row, index) in (self.top..self.items.len().min(self.top + rows)).enumerate() {
            let item = &self.items[index];
            let y = y0 + row as i32 * ROW_H;
            let selected = index == self.selected;
            if selected {
                c.rect(
                    Rect {
                        x: area.x + 2,
                        y,
                        w: area.w - 4,
                        h: ROW_H,
                    },
                    ACCENT,
                );
            }
            let detail_w = Font::Small.width(&item.detail);
            let columns = ((area.w - 28 - detail_w) / 8).max(1) as usize;
            let color = if selected { TEXT } else { item.color };
            c.text(
                area.x + 8,
                y + 1,
                &clip(&item.label, columns),
                color,
                Font::Normal,
            );
            let detail_color = if selected { TEXT } else { MUTED };
            c.text(
                area.x + area.w - detail_w - 14,
                y + 5,
                &item.detail,
                detail_color,
                Font::Small,
            );
        }
        // Scroll marks: a small bar on the right edge.
        if self.items.len() > rows {
            let h = area.h * rows as i32 / self.items.len() as i32;
            let y = area.y + area.h * self.top as i32 / self.items.len() as i32;
            c.rect(
                Rect {
                    x: area.x + area.w - 4,
                    y,
                    w: 2,
                    h: h.max(4),
                },
                MUTED,
            );
        }
    }
}

/// Single-line text entry.
pub struct TextField {
    pub text: String,
    pub max: usize,
}

impl TextField {
    pub fn key(&mut self, key: UiKey) -> bool {
        match key {
            UiKey::Char(ch) if self.text.chars().count() < self.max => self.text.push(ch),
            UiKey::Backspace => {
                self.text.pop();
            }
            _ => return false,
        }
        true
    }

    pub fn draw(&self, c: &mut Canvas, x: i32, y: i32, w: i32) {
        c.rect(Rect { x, y, w, h: 22 }, PANEL);
        let columns = ((w - 16) / 8).max(1) as usize;
        let count = self.text.chars().count();
        let visible: String = self
            .text
            .chars()
            .skip(count.saturating_sub(columns - 1))
            .collect();
        let end = c.text(x + 6, y + 3, &visible, TEXT, Font::Normal);
        c.rect(
            Rect {
                x: end + 1,
                y: y + 3,
                w: 2,
                h: 16,
            },
            ACCENT,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_vga_preserves_columns_and_averages_row_pairs() {
        let mut c = Canvas::with_horizontal_samples(400, 240, 2);
        let stride = 647;
        let mut rgba = vec![0; stride * 482 * 4];
        let from = Rect {
            x: 3,
            y: 2,
            w: 640,
            h: 480,
        };
        for y in 0..480 {
            for x in 0..640 {
                let i = ((y + 2) * stride + x + 3) * 4;
                rgba[i..i + 4].copy_from_slice(&[
                    if x % 2 == 0 { 255 } else { 0 },
                    if y % 2 == 0 { 255 } else { 0 },
                    (y / 2) as u8,
                    (x ^ y) as u8,
                ]);
            }
        }
        c.fill(ACCENT);
        c.blit_aspect_rgba(&rgba, stride, from);
        for (y, row) in c.pixels.chunks_exact(800).enumerate() {
            for (x, &pixel) in row.iter().enumerate() {
                let want = if (80..720).contains(&x) {
                    rgb(if x % 2 == 0 { 255 } else { 0 }, 128, y as u8)
                } else {
                    ACCENT
                };
                assert_eq!(pixel, want, "sample ({x},{y})");
            }
        }

        // An odd sample width must survive fitting in logical coordinates.
        let mut small = Canvas::with_horizontal_samples(5, 2, 2);
        small.blit_aspect_rgba(
            &[255; 5 * 4 * 4],
            5,
            Rect {
                x: 0,
                y: 0,
                w: 5,
                h: 4,
            },
        );
        assert_eq!(
            &small.pixels[..10],
            &[0, 0, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0, 0, 0]
        );
    }

    #[test]
    fn retained_paired_rows_match_full_aspect_scaling() {
        let mut full = Canvas::with_horizontal_samples(6, 4, 2);
        let mut retained = Canvas::with_horizontal_samples(6, 4, 2);
        let source = Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        };
        let to = full.aspect_rect(source).unwrap();
        let mut rgba: Vec<_> = (0..8 * 8 * 4).map(|i| (i * 31) as u8).collect();
        full.blit_aspect_rgba(&rgba, 8, source);
        retained.blit_paired_rows(to, &rgba, 0..8);
        assert_eq!(retained.pixels, full.pixels);
        for row in [1, 4, 7] {
            rgba[row * 32..(row + 1) * 32].fill(0xac);
            full.blit_aspect_rgba(&rgba, 8, source);
            let band = retained.blit_paired_rows(to, &rgba, row..row + 1);
            assert_eq!(band, row / 2..row / 2 + 1);
            assert_eq!(retained.pixels, full.pixels);
        }
        assert!(retained.blit_paired_rows(to, &rgba, 3..3).is_empty());
    }

    #[test]
    fn wide_fractional_filter_weights_each_axis_independently() {
        let mut c = Canvas::with_horizontal_samples(2, 2, 2);
        let to = Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 2,
        };
        let image = |width: usize| -> Vec<u8> {
            (0..3)
                .flat_map(|y| {
                    (0..width).flat_map(move |x| [if x == 1 { 200 } else { 0 }, 120 * y, 255, 255])
                })
                .collect()
        };
        // 5 -> 4 columns. The bright column covers 1/5 then 3/5 of the
        // first two output samples. Three rows have 2:1 then 1:2 coverage.
        for (width, red) in [(5, [40, 120, 0, 0]), (2, [0, 0, 200, 200])] {
            c.blit_rgba(
                to,
                &image(width),
                width,
                Rect {
                    x: 0,
                    y: 0,
                    w: width as i32,
                    h: 3,
                },
            );
            for (y, green) in [40, 200].into_iter().enumerate() {
                assert_eq!(
                    &c.pixels[y * 4..y * 4 + 4],
                    &red.map(|r| rgb(r, green, 255))
                );
            }
        }
    }

    #[test]
    fn wide_menu_uses_square_logical_pixels() {
        let mut normal = Canvas::new(16, 10);
        let mut wide = Canvas::with_horizontal_samples(16, 10, 2);
        for c in [&mut normal, &mut wide] {
            c.fill(BG);
            c.rect(
                Rect {
                    x: -1,
                    y: 1,
                    w: 12,
                    h: 4,
                },
                ACCENT,
            );
            c.text(4, 0, "VM", TEXT, Font::Small);
            c.dim(Rect {
                x: 7,
                y: -1,
                w: 5,
                h: 5,
            });
        }
        for (&pixel, pair) in normal.pixels.iter().zip(wide.pixels.chunks_exact(2)) {
            assert_eq!(pair, &[pixel, pixel]);
        }
    }

    #[test]
    fn half_scale_averages_clipped_rgba_blocks_with_source_pitch() {
        let stride = 9;
        let rgba: Vec<u8> = (0..stride * 8 * 4)
            .map(|i| (i * 73 + i / 7) as u8)
            .collect();
        let from = Rect {
            x: 1,
            y: 1,
            w: 6,
            h: 6,
        };
        for (x, y) in [(0, 0), (-1, -1), (1, 1), (5, 0)] {
            let to = Rect { x, y, w: 3, h: 3 };
            let mut canvas = Canvas::new(3, 3);
            canvas.fill(ACCENT);
            canvas.blit_rgba(to, &rgba, stride, from);
            for dy in 0..3 {
                for dx in 0..3 {
                    let expected = if (x..x + 3).contains(&dx) && (y..y + 3).contains(&dy) {
                        let sx = (from.x + (dx - x) * 2) as usize;
                        let sy = (from.y + (dy - y) * 2) as usize;
                        let mut sums = [0u16; 3];
                        for (ox, oy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                            let pos = ((sy + oy) * stride + sx + ox) * 4;
                            for i in 0..3 {
                                sums[i] += u16::from(rgba[pos + i]);
                            }
                        }
                        let [r, g, b] = sums.map(|v| (v / 4) as u8);
                        rgb(r, g, b)
                    } else {
                        ACCENT
                    };
                    assert_eq!(canvas.pixels[(dy * 3 + dx) as usize], expected);
                }
            }
        }
    }
}
