//! Center-sampled nearest scaling into the RGB565 top LCD canvas.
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

pub struct Nearest {
    geometry: Geometry,
    x: Vec<usize>,
    /// One entry per distinct guest row, paired with its first destination row.
    rows: Vec<(u16, usize)>,
}

impl Nearest {
    pub fn for_geometry(cache: &mut Option<Arc<Self>>, geometry: Geometry) -> &Arc<Self> {
        if cache.as_ref().is_none_or(|map| map.geometry != geometry) {
            *cache = Some(Arc::new(Self::new(geometry)));
        }
        cache.as_ref().unwrap()
    }

    fn new(geometry: Geometry) -> Self {
        let Geometry { from, to, .. } = geometry;
        let axis = |origin, source, dest| {
            (0..dest).map(move |i| (origin + (2 * i + 1) * source / (2 * dest)) as usize)
        };
        let x = axis(from.x, from.w, to.w).collect();
        let mut rows = Vec::new();
        for (dy, y) in axis(from.y, from.h, to.h).enumerate() {
            if rows.last().is_none_or(|&(last, _)| last != y as u16) {
                rows.push((y as u16, dy));
            }
        }
        Self { geometry, x, rows }
    }

    pub fn source_rows(&self) -> impl Iterator<Item = u16> + '_ {
        self.rows.iter().map(|&(y, _)| y)
    }

    pub fn draw(
        &self,
        panel: &mut [u16],
        line: &mut Vec<u16>,
        mut decode: impl FnMut(usize, u16, &mut [u16]),
    ) {
        let Geometry {
            size,
            from,
            to,
            columns,
        } = self.geometry;
        let top = to.y as usize * columns;
        let bottom = (to.y + to.h) as usize * columns;
        let left = to.x as usize;
        let right = left + self.x.len();
        panel[..top].fill(0);
        panel[bottom..].fill(0);
        line.resize(usize::from(size.0), 0);
        for (i, &(sy, dy)) in self.rows.iter().enumerate() {
            let offset = top + dy * columns;
            let row = &mut panel[offset..offset + columns];
            row[..left].fill(0);
            row[right..].fill(0);
            let pixels = &mut row[left..right];
            if pixels.len() == line.len() && from.w == to.w {
                decode(i, sy, pixels);
            } else {
                decode(i, sy, line);
                if from.w == to.w {
                    pixels.copy_from_slice(&line[from.x as usize..(from.x + from.w) as usize]);
                } else {
                    for (p, &sx) in pixels.iter_mut().zip(&self.x) {
                        *p = line[sx];
                    }
                }
            }
            let end = self
                .rows
                .get(i + 1)
                .map_or(to.h as usize, |&(_, next)| next);
            for repeat in dy + 1..end {
                panel.copy_within(offset..offset + columns, top + repeat * columns);
            }
        }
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
    line: Vec<u16>,
}

impl Renderer {
    pub fn graphics<'a>(
        &mut self,
        map: &Nearest,
        decoder: &RowDecoder,
        row: impl Fn(usize, u16) -> &'a [u8],
        strip: &[u16],
    ) -> &[u16] {
        self.pixels.resize(map.geometry.columns * 240, 0);
        map.draw(&mut self.pixels, &mut self.line, |i, y, out| {
            decoder.rgb565(row(i, y), out)
        });
        composite(&mut self.pixels, strip);
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Canvas;

    #[test]
    fn panel_samples_pixel_centers_across_mode_and_view_changes() {
        let mut cache = None;
        for (width, height, cols, stretch) in [
            (640, 480, 800, false),
            (640, 480, 400, false),
            (640, 480, 400, true),
            (640, 340, 800, false),
            (320, 200, 400, false),
            (511, 287, 800, false),
        ] {
            let c = Canvas::with_horizontal_samples(400, 240, cols / 400);
            let from = Rect {
                x: 0,
                y: 0,
                w: width,
                h: height,
            };
            let to = if stretch {
                Rect {
                    x: 0,
                    y: 0,
                    w: cols,
                    h: 240,
                }
            } else {
                c.aspect_rect(from).unwrap()
            };
            if width == 640 && height == 480 && !stretch {
                assert_eq!((to.x, to.w, to.h), (cols / 10, cols * 4 / 5, 240));
            }
            let geometry = Geometry {
                size: (width as u16, height as u16),
                from,
                to,
                columns: cols as usize,
            };
            let map = Nearest::for_geometry(&mut cache, geometry).clone();
            assert!(Arc::ptr_eq(
                &map,
                Nearest::for_geometry(&mut cache, geometry)
            ));
            let mut panel = vec![0xbeef; cols as usize * 240];
            let mut decoded = Vec::new();
            let pattern = |x: usize, y: usize| (x ^ (y * 251)) as u16;
            map.draw(&mut panel, &mut Vec::new(), |_, sy, row| {
                decoded.push(sy);
                for (x, p) in row.iter_mut().enumerate() {
                    *p = pattern(x, usize::from(sy));
                }
            });
            assert!(decoded.windows(2).all(|pair| pair[0] < pair[1]));
            for (i, &got) in panel.iter().enumerate() {
                let x = i as i32 % cols - to.x;
                let y = i as i32 / cols - to.y;
                let expected = if (0..to.w).contains(&x) && (0..to.h).contains(&y) {
                    let sample = |v, n, d| {
                        ((f64::from(v) + 0.5) * f64::from(n) / f64::from(d)).floor() as usize
                    };
                    pattern(sample(x, width, to.w), sample(y, height, to.h))
                } else {
                    0
                };
                assert_eq!(got, expected, "{width}x{height} on {cols}, pixel {i}");
            }
        }
        let mut g = cache.as_ref().unwrap().geometry;
        g.from = Rect {
            x: 5,
            y: 17,
            w: 399,
            h: 239,
        };
        g.to = Rect {
            x: 1,
            y: 0,
            w: 798,
            h: 239,
        };
        let map = Nearest::for_geometry(&mut cache, g);
        assert_eq!(
            (
                map.x[0],
                map.x[797],
                map.rows[0].0,
                map.rows.last().unwrap().0
            ),
            (5, 403, 17, 255)
        );
        g.from.y += 1;
        assert_eq!(Nearest::for_geometry(&mut cache, g).rows[0].0, 18);
    }
}
