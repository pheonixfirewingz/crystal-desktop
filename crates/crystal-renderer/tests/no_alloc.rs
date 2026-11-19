//! Verifies that 100×100 path, rounded rect, inner stroke, glass tint, and
//! mask blit operations allocate zero heap memory after warm-up.

use crystal_renderer::{
    AlphaMask, Canvas, CornerRadii, GlassColors, InnerStroke, Path, PathFiller, Rect, rgba,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAllocator;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn measure_allocs(f: impl FnOnce()) -> usize {
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    f();
    COUNTING.store(false, Ordering::SeqCst);
    ALLOC_COUNT.load(Ordering::SeqCst)
}

#[test]
fn fill_100x100_allocates_nothing_after_warmup() {
    let rect = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 100,
    };
    let radii = CornerRadii::new(16.0, 12.0, 8.0, 20.0);

    let mut path = Path::new();
    path.push_rounded_rect(rect, radii);
    let mut filler = PathFiller::new();
    let mut mask = AlphaMask::new(100, 100);
    let mut pixels = vec![0xff18_2438u32; 100 * 100];
    let glass = GlassColors {
        glass_hi: rgba(0xff_ffff, 184),
        glass: rgba(0xff_ffff, 117),
        rim: rgba(0xff_ffff, 242),
        edge: rgba(0x14_1e3c, 28),
        shade: rgba(0x14_1e3c, 15),
        shadow: Some(rgba(0x18_2040, 46)),
    };

    // Warm up PathFiller, thread-local path scratch, AlphaMask, and GammaLut.
    filler.fill_mask(&path, &mut mask);
    {
        let mut canvas = Canvas::new(&mut pixels, 100, 100);
        filler.fill_canvas(&path, &mut canvas, 0x80ff_4080);
        canvas.rounded_fill_corners(rect, radii, 0x8020_4080);
        canvas.rounded_border_corners(rect, radii, 2.0, 0xffff_ffff);
        canvas.inner_stroke(rect, radii, InnerStroke::Top, 0xffff_ffff);
        canvas.inner_stroke(rect, radii, InnerStroke::Bottom, 0x4000_0000);
        canvas.glass_tint(
            Rect {
                x: 10,
                y: 10,
                width: 80,
                height: 60,
            },
            radii,
            glass,
        );
        canvas.blit_alpha_mask(0, 0, &mask, 0xffff_ffff);
        canvas.blit_mask_gamma(0, 0, 100, 100, mask.pixels(), 0xffff_ffff);
    }

    assert_eq!(
        measure_allocs(|| filler.fill_mask(&path, &mut mask)),
        0,
        "PathFiller::fill_mask allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            filler.fill_canvas(&path, &mut canvas, 0x80ff_4080);
        }),
        0,
        "PathFiller::fill_canvas allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            canvas.rounded_fill_corners(rect, radii, 0x8020_4080);
        }),
        0,
        "Canvas::rounded_fill_corners allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            canvas.rounded_border_corners(rect, radii, 2.0, 0xffff_ffff);
        }),
        0,
        "Canvas::rounded_border_corners allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            canvas.inner_stroke(rect, radii, InnerStroke::Top, 0xffff_ffff);
            canvas.inner_stroke(rect, radii, InnerStroke::Bottom, 0x4000_0000);
        }),
        0,
        "Canvas::inner_stroke allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            canvas.glass_tint(
                Rect {
                    x: 10,
                    y: 10,
                    width: 80,
                    height: 60,
                },
                radii,
                glass,
            );
        }),
        0,
        "Canvas::glass_tint allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            canvas.blit_alpha_mask(0, 0, &mask, 0xffff_ffff);
        }),
        0,
        "Canvas::blit_alpha_mask allocated after warm-up"
    );
    assert_eq!(
        measure_allocs(|| {
            let mut canvas = Canvas::new(&mut pixels, 100, 100);
            canvas.blit_mask_gamma(0, 0, 100, 100, mask.pixels(), 0xffff_ffff);
        }),
        0,
        "Canvas::blit_mask_gamma allocated after warm-up"
    );
}
