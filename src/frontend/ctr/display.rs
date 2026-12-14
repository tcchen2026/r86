//! Filter shrinking axes by pixel coverage. Magnification uses pixel centers.
use super::ui::Rect;
use r86::devices::vga::RowDecoder;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub size: (u16, u16),
    pub from: Rect,
    pub to: Rect,
    pub columns: usize,
}

// Separate RGB565 into three lanes with room for five fractional bits.
// The largest sum is 63 * 32 + 16, which fits in the top eleven bits.
const LANES: u32 = 0x07e0_f81f;
const ROUND: u32 = (1 << 25) | (1 << 15) | (1 << 4);

#[inline]
fn expand(pixel: u16) -> u32 {
    let p = u32::from(pixel);
    (p | (p << 16)) & LANES
}

#[inline]
fn rounded_lanes(sum: u32) -> u32 {
    ((sum + ROUND) >> 5) & LANES
}

#[inline]
fn finish(sum: u32) -> u16 {
    let lanes = rounded_lanes(sum);
    (lanes | (lanes >> 16)) as u16
}

// Round each channel independently, including across the two halfwords.
#[inline]
fn mean(a: u32, b: u32) -> u32 {
    (a | b) - (((a ^ b) & 0xf7de_f7de) >> 1)
}

fn pair_rows(top: &[u16], bottom: &mut [u16]) {
    let (a, tail_a) = top.as_chunks::<2>();
    let (b, tail_b) = bottom.as_chunks_mut::<2>();
    let word = |p: &[u16; 2]| u32::from(p[0]) | (u32::from(p[1]) << 16);
    for (a, b) in a.iter().zip(b) {
        let avg = mean(word(a), word(b));
        *b = [avg as u16, (avg >> 16) as u16];
    }
    if let ([a], [b]) = (tail_a, tail_b) {
        *b = mean(u32::from(*a), u32::from(*b)) as u16;
    }
}

#[inline]
fn five_to_four([a, b, c, d, e]: [u32; 5]) -> [u16; 4] {
    [
        finish(26 * a + 6 * b),
        finish(19 * b + 13 * c),
        finish(13 * c + 19 * d),
        finish(6 * d + 26 * e),
    ]
}

#[inline]
fn five_to_two([a, b, c, d, e]: [u32; 5]) -> [u16; 2] {
    [finish(13 * (a + b) + 6 * c), finish(6 * c + 13 * (d + e))]
}

// One 5:2 vertical phase in packed VBE. Keep RGB lanes apart between
// passes. The fractional boundary row contributes 6/32 of each result.
fn svga<const N: usize>(
    a: &[u16],
    b: &[u16],
    edge: &[u16],
    out: &mut [u16],
    narrow: impl Fn([u32; 5]) -> [u16; N],
) {
    let groups = a
        .as_chunks::<5>()
        .0
        .iter()
        .zip(b.as_chunks::<5>().0)
        .zip(edge.as_chunks::<5>().0);
    for (((a, b), edge), dst) in groups.zip(out.as_chunks_mut::<N>().0) {
        *dst = narrow([0, 1, 2, 3, 4].map(|i| {
            let read = |row: &[u16; 5]| expand(u16::from_le(row[i]));
            rounded_lanes(13 * (read(a) + read(b)) + 6 * read(edge))
        }));
    }
}

enum Axis {
    Same,
    Grow(Vec<usize>),
    Half,
    // Each span points into a flat list of (source index, weight) pairs.
    Shrink {
        offsets: Vec<usize>,
        taps: Vec<(usize, u32)>,
    },
}

impl Axis {
    fn new(src: usize, dst: usize) -> Self {
        if src == dst {
            return Self::Same;
        }
        if src < dst {
            return Self::Grow((0..dst).map(|i| (2 * i + 1) * src / (2 * dst)).collect());
        }
        if src == dst * 2 {
            return Self::Half;
        }
        let mut offsets = Vec::with_capacity(dst + 1);
        let mut taps = Vec::with_capacity(src + dst);
        offsets.push(0);
        for i in 0..dst {
            // Round cumulative coverage so the weights always sum to 32.
            let start = i * src;
            let end = start + src;
            let mut previous = 0;
            for s in start / dst..end.div_ceil(dst) {
                let covered = ((s + 1) * dst).min(end) - start;
                let weight = (covered * 32 + src / 2) / src;
                taps.push((s, (weight - previous) as u32));
                previous = weight;
            }
            offsets.push(taps.len());
        }
        Self::Shrink { offsets, taps }
    }

    fn horizontal(&self, src: &[u16], dst: &mut [u16]) {
        match self {
            Self::Same => dst.copy_from_slice(src),
            Self::Grow(_) if src.len() * 5 == dst.len() * 4 => {
                // Desktop at 640x340 in wide mode.
                for (&[a, b, c, d], pixels) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<5>().0)
                {
                    *pixels = [a, b, c, c, d];
                }
            }
            Self::Grow(xs) => {
                for (pixel, &x) in dst.iter_mut().zip(xs) {
                    *pixel = src[x];
                }
            }
            Self::Half => {
                for (pixel, &[a, b]) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
                    *pixel = mean(u32::from(a), u32::from(b)) as u16;
                }
            }
            Self::Shrink { .. } if src.len() * 4 == dst.len() * 5 => {
                // 800 to 640. One four-output phase consumes five source samples.
                for (input, pixels) in src
                    .as_chunks::<5>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0)
                {
                    *pixels = five_to_four(input.map(expand));
                }
            }
            Self::Shrink { .. } if src.len() * 2 == dst.len() * 5 => {
                // 800 to 320 on a 400-column panel.
                for (input, pixels) in src
                    .as_chunks::<5>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<2>().0)
                {
                    *pixels = five_to_two(input.map(expand));
                }
            }
            Self::Shrink { .. } if src.len() * 5 == dst.len() * 8 => {
                for (input, pixels) in src
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<5>().0)
                {
                    let [a, b, c, d, e, f, g, h] = input.map(expand);
                    *pixels = [
                        finish(20 * a + 12 * b),
                        finish(8 * b + 20 * c + 4 * d),
                        finish(16 * (d + e)),
                        finish(4 * e + 20 * f + 8 * g),
                        finish(12 * g + 20 * h),
                    ];
                }
            }
            Self::Shrink { offsets, taps } => {
                for (pixel, span) in dst.iter_mut().zip(offsets.windows(2)) {
                    let mut sum = 0;
                    for &(x, w) in &taps[span[0]..span[1]] {
                        sum += expand(src[x]) * w;
                    }
                    *pixel = finish(sum);
                }
            }
        }
    }
}

// The two- and three-row cases cover common noninteger reductions.
// Select the kernel once per row and keep each channel sum in a register.
fn filter_rows(rows: &[Vec<u16>], span: &[(usize, u32)], out: &mut [u16]) {
    match *span {
        [(_, a), (_, b)] => {
            for ((p, &u), &v) in out.iter_mut().zip(&rows[0]).zip(&rows[1]) {
                *p = finish(a * expand(u) + b * expand(v));
            }
        }
        [(_, a), (_, b), (_, c)] => {
            for (((p, &u), &v), &w) in out.iter_mut().zip(&rows[0]).zip(&rows[1]).zip(&rows[2]) {
                *p = finish(a * expand(u) + b * expand(v) + c * expand(w));
            }
        }
        _ => {
            for (x, p) in out.iter_mut().enumerate() {
                *p = finish(
                    rows.iter()
                        .zip(span)
                        .map(|(row, &(_, w))| expand(row[x]) * w)
                        .sum(),
                );
            }
        }
    }
}

pub struct ScaleMap {
    geometry: Geometry,
    x: Axis,
    y: Axis,
}

#[derive(Default)]
pub struct Lines {
    rows: Vec<Vec<u16>>,
    filtered: Vec<u16>,
}

impl ScaleMap {
    pub fn for_geometry(cache: &mut Option<Arc<Self>>, geometry: Geometry) -> &Arc<Self> {
        if cache.as_ref().is_none_or(|map| map.geometry != geometry) {
            let Geometry { from, to, .. } = geometry;
            *cache = Some(Arc::new(Self {
                geometry,
                x: Axis::new(from.w as usize, to.w as usize),
                y: Axis::new(from.h as usize, to.h as usize),
            }));
        }
        cache.as_ref().unwrap()
    }

    pub fn source_rows(&self) -> std::ops::Range<u16> {
        let from = self.geometry.from;
        from.y as u16..(from.y + from.h) as u16
    }

    fn raster(&self, panel: &mut [u16], mut draw: impl FnMut(usize, &mut [u16])) {
        let Geometry { to, columns, .. } = self.geometry;
        let top = to.y as usize * columns;
        let bottom = (to.y + to.h) as usize * columns;
        let left = to.x as usize;
        let right = (to.x + to.w) as usize;
        panel[..top].fill(0);
        panel[bottom..].fill(0);
        for dy in 0..to.h as usize {
            let pos = top + dy * columns;
            if let Axis::Grow(rows) = &self.y
                && dy != 0
                && rows[dy] == rows[dy - 1]
            {
                panel.copy_within(pos - columns..pos, pos);
                continue;
            }
            let row = &mut panel[pos..pos + columns];
            row[..left].fill(0);
            row[right..].fill(0);
            let pixels = &mut row[left..right];
            draw(dy, pixels);
        }
    }

    // A clipped last row selects the normal decoder and its zero padding.
    fn packed<'a>(&self, panel: &mut [u16], row: impl Fn(u16) -> &'a [u8]) -> bool {
        let Geometry { from, to, .. } = self.geometry;
        let y = from.y as u16;
        if from.x != 0 || row(self.source_rows().end - 1).len() < from.w as usize * 2 {
            return false;
        }
        if from.w == to.w && from.h == to.h * 2 && from.w % 2 == 0 {
            self.raster(panel, |dy, pixels| {
                let top = y + 2 * dy as u16;
                let a = row(top).as_chunks::<4>().0;
                let b = row(top + 1).as_chunks::<4>().0;
                for ((&a, &b), dst) in a.iter().zip(b).zip(pixels.as_chunks_mut::<2>().0) {
                    let v = mean(u32::from_le_bytes(a), u32::from_le_bytes(b));
                    *dst = [v as u16, (v >> 16) as u16];
                }
            });
        } else if from.h * 2 == to.h * 5 && (from.w * 4 == to.w * 5 || from.w * 2 == to.w * 5) {
            let words = |sy| {
                // SAFETY: the immutable VRAM snapshot consists of initialized
                // bytes. Every u16 pattern is valid. Reject a misaligned start.
                let (prefix, pixels, _) = unsafe { row(sy).align_to::<u16>() };
                prefix.is_empty().then_some(pixels)
            };
            let mut aligned = true;
            self.raster(panel, |dy, pixels| {
                let top = y + 5 * (dy / 2) as u16;
                let i = if dy % 2 == 0 { top } else { top + 3 };
                let (Some(a), Some(b), Some(edge)) = (words(i), words(i + 1), words(top + 2))
                else {
                    aligned = false;
                    return;
                };
                if from.w * 4 == to.w * 5 {
                    svga(a, b, edge, pixels, five_to_four);
                } else {
                    svga(a, b, edge, pixels, five_to_two);
                }
            });
            return aligned;
        } else {
            return false;
        }
        true
    }

    pub fn draw(
        &self,
        panel: &mut [u16],
        lines: &mut Lines,
        mut decode: impl FnMut(u16, &mut [u16]),
    ) {
        let Geometry { from, to, size, .. } = self.geometry;
        let width = usize::from(size.0);
        let direct = width == to.w as usize && matches!(self.x, Axis::Same);
        let Lines { rows, filtered } = lines;
        let count = (from.h as usize).div_ceil(to.h as usize) + 1;
        rows.resize_with(count, Vec::new);
        for row in rows.iter_mut() {
            row.resize(width, 0);
        }
        if !direct {
            filtered.resize(width, 0);
        }
        let mut last = None;
        self.raster(panel, |dy, pixels| {
            let out = if direct {
                &mut *pixels
            } else {
                &mut filtered[..]
            };
            let y = from.y as u16;
            match &self.y {
                Axis::Same => decode(y + dy as u16, out),
                Axis::Grow(rows) => decode(y + rows[dy] as u16, out),
                Axis::Half => {
                    let sy = y + 2 * dy as u16;
                    decode(sy, &mut rows[0]);
                    decode(sy + 1, out);
                    pair_rows(&rows[0], out);
                }
                Axis::Shrink { offsets, taps } => {
                    let span = &taps[offsets[dy]..offsets[dy + 1]];
                    // Only the last row can also contribute to the next output.
                    let reuse = last == Some(span[0].0);
                    for (i, &(sy, _)) in span.iter().enumerate().skip(usize::from(reuse)) {
                        decode(y + sy as u16, &mut rows[i]);
                    }
                    filter_rows(rows, span, out);
                    rows.swap(0, span.len() - 1);
                    last = Some(span[span.len() - 1].0);
                }
            }
            if !direct {
                self.x.horizontal(
                    &filtered[from.x as usize..(from.x + from.w) as usize],
                    pixels,
                );
            }
        });
    }
}

/// The keyboard and toast form an adjacent, full-width strip at the bottom.
/// Their opaque glyphs and keys use nonzero colors. Zero dims the guest twice.
pub fn composite(panel: &mut [u16], strip: &[u16]) {
    let start = panel.len() - strip.len();
    for (dst, &ui) in panel[start..].iter_mut().zip(strip) {
        *dst = if ui == 0 { (*dst >> 2) & 0x39e7 } else { ui };
    }
}

#[derive(Default)]
pub struct Renderer {
    pixels: Vec<u16>,
    lines: Lines,
}

impl Renderer {
    pub fn graphics<'a>(
        &mut self,
        map: &ScaleMap,
        decoder: &RowDecoder,
        row: impl Fn(u16) -> &'a [u8],
        strip: &[u16],
    ) -> &[u16] {
        self.pixels.resize(map.geometry.columns * 240, 0);
        if !matches!(decoder, RowDecoder::Bgr565) || !map.packed(&mut self.pixels, &row) {
            map.draw(&mut self.pixels, &mut self.lines, |y, out| {
                decoder.rgb565(row(y), out)
            });
        }
        composite(&mut self.pixels, strip);
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Canvas;

    // Full precision coverage, independent of the packed fixed-point path.
    fn sample(i: usize, n: usize, d: usize, pixel: impl Fn(usize) -> f64) -> f64 {
        if n <= d {
            return pixel(((i as f64 + 0.5) * n as f64 / d as f64).floor() as usize);
        }
        let a = i as f64 * n as f64 / d as f64;
        let b = (i + 1) as f64 * n as f64 / d as f64;
        let mut sum = 0.;
        for j in a.floor() as usize..b.ceil() as usize {
            sum += pixel(j) * (b.min((j + 1) as f64) - a.max(j as f64));
        }
        (sum / (b - a)).round()
    }

    #[test]
    fn graphics_preserve_coverage_across_mode_and_view_changes() {
        let mut cache = None;
        let mut lines = Lines::default();
        for (w, h, cols, stretch) in [
            (640, 480, 800, false),
            (640, 480, 400, false),
            (640, 480, 400, true),
            (640, 340, 800, false),
            (320, 200, 400, false),
            (320, 200, 800, false),
            (800, 600, 800, false),
            (800, 600, 400, false),
            (640, 340, 400, false),
            (1280, 1024, 800, false),
            (511, 287, 800, false),
            (641, 480, 800, true),
        ] {
            let canvas = Canvas::with_horizontal_samples(400, 240, cols / 400);
            let from = Rect { x: 0, y: 0, w, h };
            let to = if stretch {
                Rect {
                    x: 0,
                    y: 0,
                    w: cols,
                    h: 240,
                }
            } else {
                canvas.aspect_rect(from).unwrap()
            };
            let g = Geometry {
                size: (w as u16, h as u16),
                from,
                to,
                columns: cols as usize,
            };
            let map = ScaleMap::for_geometry(&mut cache, g).clone();
            assert!(Arc::ptr_eq(&map, ScaleMap::for_geometry(&mut cache, g)));
            let pattern = |x: usize, y: usize| ((x * 151) ^ (y * 7919)) as u16;
            let mut panel = vec![0xbeef; cols as usize * 240];
            let mut decoded = Vec::new();
            map.draw(&mut panel, &mut lines, |y, row| {
                decoded.push(y);
                for (x, p) in row.iter_mut().enumerate() {
                    *p = pattern(x, usize::from(y));
                }
            });
            assert!(decoded.into_iter().eq(0..h as u16));
            for (i, &got) in panel.iter().enumerate() {
                let x = i as i32 % cols - to.x;
                let y = i as i32 / cols - to.y;
                if !(0..to.w).contains(&x) || !(0..to.h).contains(&y) {
                    assert_eq!(got, 0);
                    continue;
                }
                for (shift, mask) in [(0, 31u16), (5, 63), (11, 31)] {
                    let expected = sample(x as usize, w as usize, to.w as usize, |sx| {
                        sample(y as usize, h as usize, to.h as usize, |sy| {
                            f64::from((pattern(sx, sy) >> shift) & mask)
                        })
                    });
                    // Exact for point samples and halves. Fractional boundaries
                    // are quantized to 1/32 on each shrinking axis.
                    let tolerance = if w <= to.w && (h <= to.h || h == 2 * to.h) {
                        0.0
                    } else {
                        2.0
                    };
                    let channel = f64::from((got >> shift) & mask);
                    assert!(
                        (channel - expected).abs() <= tolerance,
                        "{w}x{h} on {cols}, {x},{y} channel {shift}: {channel} vs {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn packed_scanout_matches_row_decoding_with_padded_and_short_rows() {
        let mut renderer = Renderer::default();
        let mut cache = None;
        let mut lines = Lines::default();
        for (w, h, dw, dh) in [(16, 8, 16, 4), (20, 15, 16, 6), (20, 15, 8, 6)] {
            let map = ScaleMap::for_geometry(
                &mut cache,
                Geometry {
                    size: (w as u16, h as u16),
                    from: Rect { x: 0, y: 0, w, h },
                    to: Rect {
                        x: 1,
                        y: 2,
                        w: dw,
                        h: dh,
                    },
                    columns: 18,
                },
            );
            let mut expected = vec![0; 18 * 240];
            for (short, offset) in [(0, 0), (5, 0), (0, 1)] {
                let pitch = w as usize * 2 + 4;
                let bytes: Vec<_> = (0..pitch * h as usize - 4 - short + offset)
                    .map(|i| (i * 23 + i / 17) as u8)
                    .collect();
                let source = |y: u16| {
                    let tail = &bytes[offset + usize::from(y) * pitch..];
                    &tail[..(pitch - 4).min(tail.len())]
                };
                map.draw(&mut expected, &mut lines, |y, dst| {
                    RowDecoder::Bgr565.rgb565(source(y), dst)
                });
                let got = renderer.graphics(map, &RowDecoder::Bgr565, source, &[]);
                assert!(
                    got == expected,
                    "{w}x{h} -> {dw}x{dh}, missing {short} bytes"
                );
            }
        }
    }

    #[test]
    fn single_scanlines_survive_either_phase_of_a_half_height_crop() {
        let mut cache = None;
        let mut lines = Lines::default();
        let mut panel = vec![0xffff; 7 * 240];
        for y in [1, 2] {
            let map = ScaleMap::for_geometry(
                &mut cache,
                Geometry {
                    size: (7, 6),
                    from: Rect {
                        x: 1,
                        y,
                        w: 5,
                        h: 4,
                    },
                    to: Rect {
                        x: 1,
                        y: 0,
                        w: 5,
                        h: 2,
                    },
                    columns: 7,
                },
            );
            let mut rows = Vec::new();
            map.draw(&mut panel, &mut lines, |sy, line| {
                rows.push(sy);
                line.copy_from_slice(if sy % 2 == 0 {
                    &[0, 0, 0xf800, 0x07e0, 0x001f, 0xffff, 0]
                } else {
                    &[0, 0xffff, 0x001f, 0xf800, 0x07e0, 0, 0]
                });
            });
            assert!(rows.into_iter().eq(map.source_rows()));
            for row in panel[..14].chunks_exact(7) {
                assert_eq!(row, [0, 0x8410, 0x8010, 0x8400, 0x0410, 0x8410, 0]);
            }
            assert!(panel[14..].iter().all(|&c| c == 0));
        }
    }
}
