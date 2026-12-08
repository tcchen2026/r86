use crate::devices::vga::{PcVga, Rect, RenderMode, ScanoutLayout};
use alloc::vec::Vec;

// Four PICA 8x8 tiles fit across a block. Even a 2048-pixel VGA scanline
// fits in one 64-bit mask. Adjacent blocks form one conversion rectangle.
const BLOCK_W: usize = 32;
const BLOCK_H: usize = 8;

// Static musl on AArch64 compares variable-length slices one byte at a time.
// Most of a dirty page is usually unchanged. Compare in 16-byte groups.
fn same_bytes(current: &[u8], previous: &[u8]) -> bool {
    let (a, a_tail) = current.as_chunks::<16>();
    let (b, b_tail) = previous.as_chunks::<16>();
    a.iter()
        .zip(b)
        .all(|(x, y)| u128::from_ne_bytes(*x) == u128::from_ne_bytes(*y))
        && a_tail == b_tail
}

/// One display's retained guest image. `seen` includes the open epoch:
/// a previously granted CPU page can still change after this display samples it.
#[derive(Default)]
pub struct Scanout {
    layout: Option<ScanoutLayout>,
    seen: u32,
    raw: Option<Vec<u8>>,
    pub regions: Vec<Rect>,
}

impl Scanout {
    pub fn new(compare_blocks: bool) -> Self {
        Self {
            raw: compare_blocks.then(Vec::new),
            ..Self::default()
        }
    }

    pub fn invalidate(&mut self) {
        self.layout = None;
    }

    pub fn pending(&self, vga: &PcVga) -> bool {
        self.seen != vga.epoch() || vga.epoch_pending() || self.layout != Some(vga.scanout())
    }

    /// Text-only frontends retain their own decoded cells.
    pub fn observe(&mut self, vga: &PcVga) {
        self.layout = Some(vga.scanout());
        self.seen = vga.epoch();
    }

    pub fn render_rows(&mut self, vga: &PcVga, out: &mut [u8]) -> Option<core::ops::Range<usize>> {
        self.render(vga, out)?;
        let Some(first) = self.regions.first() else {
            return Some(0..0);
        };
        let bottom = self.regions.iter().map(|r| r.y + r.h).max().unwrap();
        Some(first.y as usize..bottom as usize)
    }

    pub fn render(&mut self, vga: &PcVga, out: &mut [u8]) -> Option<()> {
        self.regions.clear();
        let frame = vga.scanout();
        let bounds = frame.info.bounds();
        if out.len() < bounds.w as usize * bounds.h as usize * 4 {
            self.invalidate();
            return None;
        }
        let seen = self.seen;
        let different_layout = self.layout.replace(frame) != Some(frame);
        self.seen = vga.epoch();
        if bounds.w == 0
            || bounds.h == 0
            || (!different_layout && seen == self.seen && !vga.epoch_pending())
        {
            return Some(());
        }

        let full = different_layout || vga.layout_epoch() >= seen;
        let graphics = !matches!(frame.info.mode, RenderMode::Text | RenderMode::Blank);
        if full || frame.info.mode == RenderMode::Text {
            if graphics && let Some(raw) = &mut self.raw {
                let visible = vga.visible_bytes(frame);
                raw.reserve_exact(visible.len().saturating_sub(raw.len()));
                raw.clear();
                raw.extend_from_slice(visible);
            }
            vga.render_rect(out, frame, bounds);
            self.regions.push(bounds);
        } else if graphics {
            let visible = vga.visible_bytes(frame);
            if let Some(raw) = &mut self.raw {
                Self::render_sparse(vga, out, frame, visible, raw, &mut self.regions, seen);
            } else {
                let stride = frame.stride();
                let bytes = frame.pixel_bytes(bounds.w as usize);
                let dirty = |y: &usize| {
                    let start = y * stride;
                    let end = (start + bytes).min(visible.len());
                    start < end && pages_changed(vga, frame.start + start, frame.start + end, seen)
                };
                let mut rows = 0..bounds.h as usize;
                if let Some(first) = rows.find(dirty) {
                    let last = rows.rfind(dirty).unwrap_or(first);
                    let band = Rect {
                        y: first as i32,
                        h: (last - first + 1) as i32,
                        ..bounds
                    };
                    vga.render_rect(out, frame, band);
                    self.regions.push(band);
                }
            }
        }
        Some(())
    }

    fn render_sparse(
        vga: &PcVga,
        out: &mut [u8],
        frame: ScanoutLayout,
        visible: &[u8],
        raw: &mut [u8],
        rects: &mut Vec<Rect>,
        seen: u32,
    ) {
        let (w, h) = (
            usize::from(frame.info.width),
            usize::from(frame.info.height),
        );
        let stride = frame.stride();
        let row_bytes = frame.pixel_bytes(w);
        let block_bytes = frame.pixel_bytes(BLOCK_W);
        let all = u64::MAX >> (64 - w.div_ceil(BLOCK_W));
        let mut previous_mask = 0;
        let mut previous_start = 0;
        for top in (0..h).step_by(BLOCK_H) {
            let bottom = (top + BLOCK_H).min(h);
            let start = top * stride;
            let end = ((bottom - 1) * stride + row_bytes).min(visible.len());
            let mut mask = 0u64;
            if start < end && pages_changed(vga, frame.start + start, frame.start + end, seen) {
                for y in top..bottom {
                    let start = (y * stride).min(end);
                    let row = start..(start + row_bytes).min(end);
                    let (new, old) = (&visible[row.clone()], &raw[row]);
                    if same_bytes(new, old) {
                        continue;
                    }
                    for (column, (a, b)) in new
                        .chunks(block_bytes)
                        .zip(old.chunks(block_bytes))
                        .enumerate()
                    {
                        let block = 1u64 << column;
                        if mask & block == 0 && !same_bytes(a, b) {
                            mask |= block;
                        }
                    }
                    if mask == all {
                        break;
                    }
                }
            }
            if mask == previous_mask {
                for rect in &mut rects[previous_start..] {
                    rect.h += (bottom - top) as i32;
                }
                continue;
            }
            previous_mask = mask;
            previous_start = rects.len();
            while mask != 0 {
                let first = mask.trailing_zeros();
                let count = (mask >> first).trailing_ones();
                let x = first as usize * BLOCK_W;
                let end = ((first + count) as usize * BLOCK_W).min(w);
                rects.push(Rect {
                    x: x as i32,
                    y: top as i32,
                    w: (end - x) as i32,
                    h: (bottom - top) as i32,
                });
                mask &= !((u64::MAX >> (64 - count)) << first);
            }
        }

        // Finish all comparisons first. Legacy pitch can make several visible
        // rows alias the same source bytes, including a zero-pitch scanout.
        for &rect in rects.iter() {
            vga.render_rect(out, frame, rect);
            if row_bytes == stride && rect == frame.info.bounds() {
                raw.copy_from_slice(visible);
                continue;
            }
            let x = frame.pixel_bytes(rect.x as usize);
            let bytes = frame.pixel_bytes(rect.w as usize);
            for y in rect.y..rect.y + rect.h {
                let start = (y as usize * stride + x).min(visible.len());
                let range = start..(start + bytes).min(visible.len());
                raw[range.clone()].copy_from_slice(&visible[range]);
            }
        }
    }
}

fn pages_changed(vga: &PcVga, start: usize, end: usize, seen: u32) -> bool {
    vga.page_epochs()[start / 4096..end.div_ceil(4096)]
        .iter()
        .any(|&stamp| stamp >= seen)
}
