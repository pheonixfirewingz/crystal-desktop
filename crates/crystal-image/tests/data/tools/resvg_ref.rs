//! Renders an SVG at its own size or SCALE times it, for crosscheck_svg.py: resvg_ref IN OUT.png [SCALE]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut options = resvg::usvg::Options::default();
    let fonts = options.fontdb_mut();
    fonts.load_system_fonts();
    fonts.set_sans_serif_family("Noto Sans");
    fonts.set_serif_family("Noto Serif");
    fonts.set_monospace_family("Noto Sans Mono");
    options.font_family = "Noto Sans".to_owned();
    let tree = resvg::usvg::Tree::from_data(&std::fs::read(&args[1]).unwrap(), &options).unwrap();
    let scale: f32 = args.get(3).map_or(1.0, |scale| scale.parse().unwrap());
    let size = tree.size().to_int_size().scale_by(scale).unwrap();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height()).unwrap();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap.save_png(&args[2]).unwrap();
}
