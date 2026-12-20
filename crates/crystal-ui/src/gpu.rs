//! GPU rendering for apps that need it (video, 3D, games), shown without a
//! copy.
//!
//! Crystal's widgets draw on the CPU into SHM: a widget frame touches a few
//! thousand pixels, which costs less energy than waking the GPU, and SHM
//! keeps one buffer per surface in ordinary memory. An app whose content
//! is GPU work opens a [`GpuSurface`] instead: Vulkan (through
//! `crystal_sys::gpu`) on the compositor's own render node, rendering into
//! images it shares as dma-bufs over `zwp_linux_dmabuf_v1`. The compositor
//! samples them in place and waits for the app's fence on the GPU, so
//! neither side blocks or copies.

use crate::client::{GpuTarget, SurfaceId, WaylandRuntime};
use crystal_renderer::Rect;
use crystal_sys::fd::AsFd;
use crystal_sys::gpu::{Device, Dmabuf, Format, Frame, Image};
use std::io;

/// Buffers per surface: one on screen, one being drawn.
const BUFFERS: usize = 2;

struct Buffer {
    image: Image,
    dmabuf: Dmabuf,
    wl_buffer: u32,
    /// The compositor holds it (shown or about to be).
    busy: bool,
}

/// A surface's GPU buffers. Draw into [`Self::acquire`]'s image with a
/// [`Frame`] from [`Self::device`], then [`Self::present`] it.
pub struct GpuSurface {
    device: Device,
    surface: SurfaceId,
    buffers: Vec<Buffer>,
}

impl GpuSurface {
    /// Opens the compositor's GPU and makes `width`×`height` buffers in a
    /// layout it reads. Fails when the compositor takes no GPU buffers (it
    /// renders in software); the app then draws into SHM.
    pub fn new(
        runtime: &mut WaylandRuntime,
        surface: SurfaceId,
        width: u32,
        height: u32,
    ) -> io::Result<Self> {
        let GpuTarget { device, formats } = runtime.gpu_target().cloned().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "the compositor takes no GPU buffers",
            )
        })?;
        let device = Device::open_hardware(Some(device))?;
        let format = Format::Argb8888;
        let modifier = device
            .scanout_modifiers(format)
            .into_iter()
            .find(|&modifier| formats.contains(&(format.fourcc(), modifier)))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no buffer layout in common with the compositor",
                )
            })?;
        let mut buffers = Vec::with_capacity(BUFFERS);
        for _ in 0..BUFFERS {
            let (image, dmabuf) = device.create_scanout(width, height, format, modifier)?;
            let wl_buffer = runtime.create_gpu_buffer(&dmabuf)?;
            buffers.push(Buffer {
                image,
                dmabuf,
                wl_buffer,
                busy: false,
            });
        }
        Ok(Self {
            device,
            surface,
            buffers,
        })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// A buffer the compositor does not hold, to draw the next frame into.
    /// `None`: both are held; wait for a release (frame pacing).
    pub fn acquire(&self) -> Option<(usize, &Image)> {
        self.buffers
            .iter()
            .enumerate()
            .find(|(_, buffer)| !buffer.busy)
            .map(|(index, buffer)| (index, &buffer.image))
    }

    /// Submits `frame` (which drew into buffer `index`) and shows it with
    /// `damage`. The app's fence is attached to the buffer, so the
    /// compositor's GPU waits for the drawing, not this process.
    pub fn present(
        &mut self,
        runtime: &mut WaylandRuntime,
        index: usize,
        frame: Frame,
        damage: &[Rect],
    ) -> io::Result<()> {
        let buffer = &mut self.buffers[index];
        if let Some(fence) = frame.submit()? {
            let plane = buffer.dmabuf.planes[0].fd.as_fd();
            if crystal_sys::gpu::write_fence(plane, fence.try_clone()?).is_err() {
                // Kernels without fence import: finish before sharing.
                let mut fds = [crystal_sys::poll::PollFd::readable(fence.as_fd())];
                crystal_sys::poll::wait(&mut fds, None)?;
            }
        }
        buffer.busy = true;
        runtime.commit_gpu_buffer(self.surface, buffer.wl_buffer, damage)
    }

    /// Call with every [`crate::client::RuntimeEvent::BufferReleased`].
    pub fn released(&mut self, wl_buffer: u32) {
        if let Some(buffer) = self.buffers.iter_mut().find(|b| b.wl_buffer == wl_buffer) {
            buffer.busy = false;
        }
    }

    pub fn destroy(self, runtime: &mut WaylandRuntime) -> io::Result<()> {
        for buffer in &self.buffers {
            runtime.destroy_gpu_buffer(buffer.wl_buffer)?;
        }
        Ok(())
    }
}
