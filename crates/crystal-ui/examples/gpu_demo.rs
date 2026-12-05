//! A window drawn by Vulkan into GPU buffers the compositor shows without
//! a copy: a colour that drifts once per frame callback, so it runs only
//! while the compositor presents frames.
//!
//! Run inside Crystal with the Vulkan renderer (`--renderer vulkan` on DRM,
//! or `--backend offscreen`).

use crystal_renderer::Rect;
use crystal_ui::client::{RuntimeEvent, SurfaceId, SurfaceSpec, WaylandRuntime};
use crystal_ui::gpu::GpuSurface;

fn main() -> std::io::Result<()> {
    let mut runtime = WaylandRuntime::connect_default()?;
    let window = SurfaceId(1);
    runtime.create_surface(
        window,
        &SurfaceSpec::toplevel("GPU demo", "crystal-gpu-demo", (640, 400)),
    )?;
    let mut gpu: Option<GpuSurface> = None;
    let mut size = (0, 0);
    let mut frame_count = 0u32;
    let mut want_frame = false;
    loop {
        while let Some(event) = runtime.poll_event()? {
            match event {
                RuntimeEvent::Configure { width, height, .. } => {
                    let wanted = (width.max(1), height.max(1));
                    if wanted != size {
                        if let Some(old) = gpu.take() {
                            old.destroy(&mut runtime)?;
                        }
                        size = wanted;
                        gpu = Some(GpuSurface::new(&mut runtime, window, size.0, size.1)?);
                    }
                    want_frame = true;
                }
                RuntimeEvent::Frame { .. } => want_frame = true,
                RuntimeEvent::BufferReleased { buffer } => {
                    if let Some(gpu) = gpu.as_mut() {
                        gpu.released(buffer);
                    }
                }
                RuntimeEvent::Close { .. } => return Ok(()),
                _ => {}
            }
        }
        if want_frame
            && let Some(surface) = gpu.as_mut()
            && let Some((index, image)) = surface.acquire()
        {
            let t = frame_count as f32 / 120.0;
            let color = [
                0.5 + 0.4 * (t * std::f32::consts::TAU).sin(),
                0.4,
                0.5 + 0.4 * (t * std::f32::consts::TAU).cos(),
                1.0,
            ];
            let mut frame = surface.device().begin_frame()?;
            frame.render(image, (0, 0, size.0, size.1), Some(color));
            surface.present(
                &mut runtime,
                index,
                frame,
                &[Rect {
                    x: 0,
                    y: 0,
                    width: size.0,
                    height: size.1,
                }],
            )?;
            frame_count += 1;
            want_frame = false;
        }
        runtime.wait(&[], None)?;
    }
}
