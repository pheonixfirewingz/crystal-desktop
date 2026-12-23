//! Verifies that 100×100 path, rounded rect, inner stroke, glass tint, and
//! mask blit operations allocate zero heap memory after warm-up.

use crystal_renderer::{
    AlphaMask, Canvas, CornerRadii, GlassColors, InnerStroke, Path, PathFiller, Rect, Transform2D,
    rgba,
};
use crystal_sys::alloc::CountingAllocator;

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator::new();

fn measure_allocs(f: impl FnOnce()) -> usize {
    GLOBAL.start();
    f();
    GLOBAL.stop()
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
    filler.fill_mask_transformed(&path, Transform2D::IDENTITY, &mut mask);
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
        canvas.blit_mask(0, 0, 100, 100, mask.pixels(), 0xffff_ffff);
        canvas.blit_mask_gamma(0, 0, 100, 100, mask.pixels(), 0xffff_ffff);
    }

    assert_eq!(
        measure_allocs(|| filler.fill_mask_transformed(&path, Transform2D::IDENTITY, &mut mask)),
        0,
        "PathFiller::fill_mask_transformed allocated after warm-up"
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
            canvas.blit_mask(0, 0, 100, 100, mask.pixels(), 0xffff_ffff);
        }),
        0,
        "Canvas::blit_mask allocated after warm-up"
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
