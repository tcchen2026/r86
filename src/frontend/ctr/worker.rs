//! One pending frame between the emulator and the New 3DS display thread.
use super::ctr_display::{Renderer, ScaleMap};
use r86::devices::vga::{RowDecoder, VgaRows};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

#[derive(Default)]
struct Frame {
    graphics: Option<(Arc<ScaleMap>, RowDecoder)>,
    raw: Vec<u8>,
    stride: usize,
    row_bytes: usize,
    // Whole UI canvas, or just the keyboard/toast strip for graphics.
    ui: Vec<u16>,
}

impl Frame {
    fn canvas(&mut self, pixels: &[u16]) {
        self.graphics = None;
        self.ui.clear();
        self.ui.extend_from_slice(pixels);
    }

    fn capture(&mut self, map: &Arc<ScaleMap>, rows: VgaRows<'_>, strip: &[u16]) {
        // Every row in the crop contributes, including both rows of a 2:1 pair.
        let (bytes, stride, row_bytes) = rows.span(map.source_rows());
        self.raw.clear();
        self.raw.reserve_exact(bytes.len());
        self.raw.extend_from_slice(bytes);
        self.stride = stride;
        self.row_bytes = row_bytes;
        self.ui.clear();
        self.ui.extend_from_slice(strip);
        self.graphics = Some((map.clone(), rows.decoder));
    }

    fn pixels<'a>(&'a self, renderer: &'a mut Renderer) -> &'a [u16] {
        match &self.graphics {
            Some((map, decoder)) => renderer.graphics(
                map,
                decoder,
                |y| {
                    let start = usize::from(y - map.source_rows().start) * self.stride;
                    let row = self.raw.get(start..).unwrap_or(&[]);
                    &row[..row.len().min(self.row_bytes)]
                },
                &self.ui,
            ),
            None => &self.ui,
        }
    }
}

#[derive(Default)]
struct Slot(AtomicPtr<Frame>);

impl Slot {
    // A swap transfers exclusive ownership of each Box. No thread observes
    // or dereferences the pointer while it belongs to the slot.
    fn exchange(&self, next: Option<Box<Frame>>) -> Option<Box<Frame>> {
        let next = next.map_or(ptr::null_mut(), Box::into_raw);
        let old = self.0.swap(next, Ordering::AcqRel);
        if old.is_null() {
            None
        } else {
            Some(unsafe { Box::from_raw(old) })
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.exchange(None);
    }
}

#[derive(Default)]
struct Mailbox {
    pending: Slot,
    recycled: Slot,
    failed: AtomicBool,
}

#[cfg(target_os = "horizon")]
unsafe extern "C" {
    fn r86_3ds_start_display(
        entry: extern "C" fn(*mut std::ffi::c_void),
        data: *mut std::ffi::c_void,
    ) -> bool;
    fn r86_3ds_wake_display();
    fn r86_3ds_wait_frame() -> bool;
    fn r86_3ds_stop_display();
}

#[cfg(target_os = "horizon")]
pub struct Worker {
    queue: Arc<Mailbox>,
    spare: Option<Box<Frame>>,
}

#[cfg(target_os = "horizon")]
impl Worker {
    pub fn start() -> Option<Self> {
        let queue = Arc::new(Mailbox::default());
        // The allocation lives until Drop joins the worker.
        unsafe { r86_3ds_start_display(run, Arc::as_ptr(&queue).cast_mut().cast()) }
            .then(|| Self { queue, spare: None })
    }

    fn submit(&mut self, fill: impl FnOnce(&mut Frame)) -> Result<(), String> {
        if self.queue.failed.load(Ordering::Acquire) {
            return Err("The display worker could not present the 3DS top framebuffer".into());
        }
        let mut frame = self
            .spare
            .take()
            .or_else(|| self.queue.recycled.exchange(None))
            .unwrap_or_default();
        fill(&mut frame);
        self.spare = self.queue.pending.exchange(Some(frame));
        unsafe { r86_3ds_wake_display() };
        Ok(())
    }

    pub fn canvas(&mut self, pixels: &[u16]) -> Result<(), String> {
        self.submit(|frame| frame.canvas(pixels))
    }

    pub fn graphics(
        &mut self,
        map: &Arc<ScaleMap>,
        rows: VgaRows<'_>,
        strip: &[u16],
    ) -> Result<(), String> {
        self.submit(|frame| frame.capture(map, rows, strip))
    }
}

#[cfg(target_os = "horizon")]
impl Drop for Worker {
    fn drop(&mut self) {
        unsafe { r86_3ds_stop_display() };
    }
}

#[cfg(target_os = "horizon")]
extern "C" fn run(data: *mut std::ffi::c_void) {
    let queue = unsafe { &*data.cast::<Mailbox>() };
    let mut renderer = Renderer::default();
    while unsafe { r86_3ds_wait_frame() } {
        if let Some(frame) = queue.pending.exchange(None) {
            if super::ctr::present(frame.pixels(&mut renderer)).is_err() {
                queue.failed.store(true, Ordering::Release);
                break;
            }
            queue.recycled.exchange(Some(frame));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ctr_display::Geometry, ui::Rect};
    use super::*;
    use r86::devices::{PcVga, vga::DEFAULT_LFB_BASE};

    #[test]
    fn newest_frame_owns_its_palette_rows_and_overlay_across_menu_switches() {
        let queue = Mailbox::default();
        let menu = |color| {
            let mut f = Box::<Frame>::default();
            f.canvas(&[color; 4]);
            f
        };
        queue.pending.exchange(Some(menu(1)));
        let in_flight = queue.pending.exchange(None).unwrap();
        queue.pending.exchange(Some(menu(2)));
        let mut vga = PcVga::new();
        for (key, value) in [(1, 8), (2, 6), (3, 8), (4, 0x41), (6, 16)] {
            vga.io_write_u16(0x1ce, key, 0);
            vga.io_write_u16(0x1cf, value, 0);
        }
        vga.io_write_u8(0x3c8, 0, 0);
        for c in [0, 0, 0, 63, 0, 0] {
            vga.io_write_u8(0x3c9, c, 0);
        }
        // Padded rows alternate between black and red. Both contribute to every output.
        for y in [1, 3] {
            assert!(vga.lfb_write_bytes(DEFAULT_LFB_BASE + 16 * y, DEFAULT_LFB_BASE, &[1; 8]));
        }
        let from = Rect {
            x: 0,
            y: 1,
            w: 8,
            h: 4,
        };
        let to = Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 2,
        };
        let mut cache = None;
        let map = ScaleMap::for_geometry(
            &mut cache,
            Geometry {
                size: (8, 6),
                from,
                to,
                columns: 8,
            },
        );
        let mut graphics = Box::<Frame>::default();
        graphics.capture(map, vga.graphics_rows().unwrap(), &[0x1234; 8]);
        drop(vga);
        let superseded = queue.pending.exchange(Some(graphics)).unwrap();
        assert_eq!(in_flight.ui, [1; 4]);
        assert_eq!(superseded.ui, [2; 4]);
        let newest = queue.pending.exchange(None).unwrap();
        let mut renderer = Renderer::default();
        let pixels = newest.pixels(&mut renderer);
        assert_eq!(pixels[..16], [0x8000; 16]);
        assert_eq!(pixels[8 * 239..], [0x1234; 8]);
        assert!(queue.pending.exchange(None).is_none());
        queue.pending.exchange(Some(newest));
        queue.pending.exchange(Some(menu(3)));
        assert_eq!(
            queue.pending.exchange(None).unwrap().pixels(&mut renderer),
            [3; 4]
        );
    }
}
