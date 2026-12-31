//! A small, safe Vulkan layer for Crystal's compositor and apps.
//!
//! `libvulkan.so.1` is loaded with `dlopen` on first use; nothing links
//! against it. The layer offers exactly what Crystal draws with: 2D images
//! (owned, exported for scan-out, or imported from a client's dma-buf),
//! fixed-layout pipelines (two sampled images and 128 bytes of push
//! constants, a four-vertex strip per draw), and frames that record uploads
//! and draws and end in a pollable sync_file.
//!
//! Safety rules the layer enforces so callers cannot misuse Vulkan:
//! - image layouts and queue-family ownership (scan-out and client buffers
//!   belong to the display or the client between frames) are tracked per
//!   image and barriers are inserted automatically;
//! - destroying an image, buffer, or pipeline that a submitted frame may
//!   still use is deferred until that frame's fence has signalled.

use super::vk;
use crate::gpu::{Blend, CopiedPart, Dmabuf, DmabufPlane, DmabufRef, Format};
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Frames that may be in flight at once.
const SLOTS: usize = 2;
/// Push-constant bytes every pipeline accepts.
pub const PUSH_BYTES: usize = 128;
/// A slot's upload buffer above this size is released once
/// [`STAGING_SMALL_FRAMES`] frames in a row needed no more than this, so a
/// large upload (the wallpaper, a whole window) does not stay resident;
/// frames that keep uploading that much, even every few frames (a video
/// slower than the output), keep their buffer and allocate nothing.
const STAGING_KEEP: usize = 256 << 10;
/// Large uploads at most this far apart are steady drawing and keep their
/// buffer: a window that redraws whole would otherwise allocate and clear one
/// every frame. It is released this long after the last of them (see
/// [`Device::trim_uploads`]). A lone upload keeps nothing, so something drawn
/// once a second causes no extra wakeup.
const STAGING_LIFETIME: Duration = Duration::from_millis(750);
/// Consecutive small-upload frames that end a large upload.
const STAGING_SMALL_FRAMES: u32 = 4;

fn error(what: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("vulkan: {what}"))
}

fn check(result: vk::Result, what: &str) -> io::Result<()> {
    if result == vk::SUCCESS {
        Ok(())
    } else {
        Err(error(format_args!("{what} failed ({result})")))
    }
}

/// The loaded library and its entry points.
struct Library {
    global: vk::GlobalFns,
    get_instance_proc_addr: vk::GetInstanceProcAddr,
}

impl Library {
    fn load() -> io::Result<Self> {
        // SAFETY: dlopen and dlsym receive NUL-terminated names; a non-null
        // vkGetInstanceProcAddr has the Vulkan loader's signature.
        unsafe {
            let handle = super::ffi::dlopen(c"libvulkan.so.1".as_ptr(), super::ffi::RTLD_NOW);
            if handle.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "vulkan: libvulkan.so.1 is not installed",
                ));
            }
            let symbol = super::ffi::dlsym(handle, c"vkGetInstanceProcAddr".as_ptr());
            if symbol.is_null() {
                return Err(error("libvulkan.so.1 lacks vkGetInstanceProcAddr"));
            }
            let get_instance_proc_addr =
                std::mem::transmute::<*mut c_void, vk::GetInstanceProcAddr>(symbol);
            let global =
                vk::GlobalFns::load(|name| get_instance_proc_addr(ptr::null_mut(), name.as_ptr()))
                    .map_err(error)?;
            Ok(Self {
                global,
                get_instance_proc_addr,
            })
        }
    }
}

/// An upload buffer, persistently mapped.
struct Staging {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u8,
    size: usize,
}

/// One frame's command buffer and the resources that live with it.
struct Slot {
    commands: vk::CommandBuffer,
    /// Recorded before `commands` in the same submit: uploads, so they never
    /// interrupt a rendering pass.
    setup: vk::CommandBuffer,
    fence: vk::Fence,
    done: vk::Semaphore,
    staging: Option<Staging>,
    /// Semaphores this slot's frames waited on (client buffer fences),
    /// reused once the slot's fence has signalled.
    waits: Vec<vk::Semaphore>,
    /// Scratch for each submit's wait stages and setup barriers, kept so a
    /// frame allocates neither.
    wait_stages: Vec<u32>,
    barriers: Vec<vk::ImageMemoryBarrier>,
    /// The serial of the frame last submitted from this slot.
    serial: u64,
    /// Whether `fence` is associated with a submitted frame not yet waited on.
    in_flight: bool,
}

/// Vulkan objects whose destruction waits for a frame.
enum Garbage {
    Image {
        image: vk::Image,
        view: vk::ImageView,
        memory: vk::DeviceMemory,
    },
    Buffer {
        buffer: vk::Buffer,
        memory: vk::DeviceMemory,
    },
    Pipeline(vk::Pipeline),
}

struct Inner {
    _library: Library,
    instance_fns: vk::InstanceFns,
    fns: vk::DeviceFns,
    instance: vk::Instance,
    physical: vk::PhysicalDevice,
    device: vk::Device,
    queue: vk::Queue,
    queue_family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    pool: vk::CommandPool,
    sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    slots: RefCell<Vec<Slot>>,
    next_slot: Cell<usize>,
    /// Serial of the frame being recorded (or the next one).
    serial: Cell<u64>,
    /// A frame is being recorded: objects released now may be in it.
    recording: Cell<bool>,
    /// Frames in a row that uploaded no more than [`STAGING_KEEP`].
    small_frames: Cell<u32>,
    /// When a frame last uploaded more than [`STAGING_KEEP`].
    last_upload: Cell<Option<Instant>>,
    /// Tests: the next `vkQueueSubmit` fails as if out of device memory.
    #[cfg(test)]
    fail_next_submit: Cell<bool>,
    garbage: RefCell<Vec<(u64, Garbage)>>,
    name: String,
    primary_node: Option<u64>,
    render_node: Option<u64>,
}

impl Inner {
    fn memory_type(&self, bits: u32, wanted: u32) -> io::Result<u32> {
        (0..self.memory.memoryTypeCount)
            .find(|&index| {
                bits & (1 << index) != 0
                    && self.memory.memoryTypes[index as usize].propertyFlags & wanted == wanted
            })
            .ok_or_else(|| error("no suitable memory type"))
    }

    /// Queues `garbage` for destruction once the frame being recorded (and
    /// every earlier one) has completed; between frames, once every
    /// submitted frame has.
    fn defer(&self, garbage: Garbage) {
        let serial = self.serial.get() - u64::from(!self.recording.get());
        self.garbage.borrow_mut().push((serial, garbage));
    }

    /// The newest serial such that it and every earlier frame completed:
    /// one below the oldest frame whose fence has not signalled.
    fn completed_serial(&self) -> u64 {
        let slots = self.slots.borrow();
        slots
            .iter()
            // SAFETY: the fences belong to this device.
            .filter(|slot| {
                slot.in_flight
                    && unsafe { (self.fns.vkGetFenceStatus)(self.device, slot.fence) }
                        != vk::SUCCESS
            })
            .map(|slot| slot.serial.saturating_sub(1))
            .min()
            .unwrap_or_else(|| self.serial.get().saturating_sub(1))
    }

    /// Queues every slot's upload buffer above [`STAGING_KEEP`] for
    /// destruction once that slot's last frame completes.
    fn release_staging(&self) {
        for slot in self.slots.borrow_mut().iter_mut() {
            if let Some(staging) = slot.staging.take_if(|staging| staging.size > STAGING_KEEP) {
                self.garbage.borrow_mut().push((
                    slot.serial,
                    Garbage::Buffer {
                        buffer: staging.buffer,
                        memory: staging.memory,
                    },
                ));
            }
        }
    }

    fn collect_garbage(&self) {
        let completed = self.completed_serial();
        let mut garbage = self.garbage.borrow_mut();
        garbage.retain(|(serial, item)| {
            if *serial > completed {
                return true;
            }
            // SAFETY: the frames that used these objects have completed.
            unsafe { self.destroy(item) };
            false
        });
    }

    /// # Safety
    /// No submitted command buffer may still use the object.
    unsafe fn destroy(&self, item: &Garbage) {
        // SAFETY: guaranteed by the caller; null handles are skipped.
        unsafe {
            match *item {
                Garbage::Image {
                    image,
                    view,
                    memory,
                } => {
                    if view != 0 {
                        (self.fns.vkDestroyImageView)(self.device, view, ptr::null());
                    }
                    (self.fns.vkDestroyImage)(self.device, image, ptr::null());
                    if memory != 0 {
                        (self.fns.vkFreeMemory)(self.device, memory, ptr::null());
                    }
                }
                Garbage::Buffer { buffer, memory } => {
                    (self.fns.vkDestroyBuffer)(self.device, buffer, ptr::null());
                    (self.fns.vkFreeMemory)(self.device, memory, ptr::null());
                }
                Garbage::Pipeline(pipeline) => {
                    (self.fns.vkDestroyPipeline)(self.device, pipeline, ptr::null())
                }
            }
        }
    }

    fn create_buffer(&self, size: usize, usage: u32) -> io::Result<Staging> {
        let info = vk::BufferCreateInfo {
            sType: vk::ST_BUFFER_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            size: size as u64,
            usage,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: ptr::null(),
        };
        let mut buffer = 0;
        // SAFETY: valid create info; the handles are destroyed on failure.
        unsafe {
            check(
                (self.fns.vkCreateBuffer)(self.device, &info, ptr::null(), &mut buffer),
                "vkCreateBuffer",
            )?;
            let mut requirements = vk::MemoryRequirements::default();
            (self.fns.vkGetBufferMemoryRequirements)(self.device, buffer, &mut requirements);
            let memory_type = match self.memory_type(
                requirements.memoryTypeBits,
                vk::MEMORY_HOST_VISIBLE | vk::MEMORY_HOST_COHERENT,
            ) {
                Ok(index) => index,
                Err(err) => {
                    (self.fns.vkDestroyBuffer)(self.device, buffer, ptr::null());
                    return Err(err);
                }
            };
            let allocate = vk::MemoryAllocateInfo {
                sType: vk::ST_MEMORY_ALLOCATE_INFO,
                pNext: ptr::null(),
                allocationSize: requirements.size,
                memoryTypeIndex: memory_type,
            };
            let mut memory = 0;
            let mut mapped = ptr::null_mut();
            let result = check(
                (self.fns.vkAllocateMemory)(self.device, &allocate, ptr::null(), &mut memory),
                "vkAllocateMemory",
            )
            .and_then(|()| {
                check(
                    (self.fns.vkBindBufferMemory)(self.device, buffer, memory, 0),
                    "vkBindBufferMemory",
                )
            })
            .and_then(|()| {
                check(
                    (self.fns.vkMapMemory)(self.device, memory, 0, u64::MAX, 0, &mut mapped),
                    "vkMapMemory",
                )
            });
            if let Err(err) = result {
                (self.fns.vkDestroyBuffer)(self.device, buffer, ptr::null());
                if memory != 0 {
                    (self.fns.vkFreeMemory)(self.device, memory, ptr::null());
                }
                return Err(err);
            }
            Ok(Staging {
                buffer,
                memory,
                mapped: mapped.cast(),
                size,
            })
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // SAFETY: waiting for the device makes every object idle; each is
        // destroyed once, children before the device and instance.
        unsafe {
            (self.fns.vkDeviceWaitIdle)(self.device);
            for (_, item) in self.garbage.borrow_mut().drain(..) {
                self.destroy(&item);
            }
            for slot in self.slots.borrow_mut().drain(..) {
                if let Some(staging) = slot.staging {
                    self.destroy(&Garbage::Buffer {
                        buffer: staging.buffer,
                        memory: staging.memory,
                    });
                }
                (self.fns.vkDestroyFence)(self.device, slot.fence, ptr::null());
                (self.fns.vkDestroySemaphore)(self.device, slot.done, ptr::null());
                for semaphore in slot.waits {
                    (self.fns.vkDestroySemaphore)(self.device, semaphore, ptr::null());
                }
            }
            (self.fns.vkDestroyPipelineLayout)(self.device, self.pipeline_layout, ptr::null());
            (self.fns.vkDestroyDescriptorSetLayout)(self.device, self.set_layout, ptr::null());
            (self.fns.vkDestroySampler)(self.device, self.sampler, ptr::null());
            (self.fns.vkDestroyCommandPool)(self.device, self.pool, ptr::null());
            (self.fns.vkDestroyDevice)(self.device, ptr::null());
            (self.instance_fns.vkDestroyInstance)(self.instance, ptr::null());
        }
    }
}

const DEVICE_EXTENSIONS: [&CStr; 6] = [
    c"VK_KHR_external_memory_fd",
    c"VK_EXT_external_memory_dma_buf",
    c"VK_EXT_image_drm_format_modifier",
    c"VK_KHR_external_semaphore_fd",
    c"VK_KHR_push_descriptor",
    c"VK_EXT_queue_family_foreign",
];

/// A GPU, opened for Crystal's rendering. Clones share the device.
#[derive(Clone)]
pub struct Device {
    inner: Rc<Inner>,
}

fn dev_t(major: i64, minor: i64) -> u64 {
    let (major, minor) = (major as u64, minor as u64);
    ((major & 0xffff_f000) << 32)
        | ((major & 0xfff) << 8)
        | ((minor & 0xffff_ff00) << 12)
        | (minor & 0xff)
}

/// Whether the calling thread is the process's only one.
fn only_thread() -> bool {
    std::fs::read_dir("/proc/self/task").is_ok_and(|tasks| tasks.count() == 1)
}

/// The kernel driver of the DRM device `node` (a `dev_t`), e.g. `i915`.
fn kernel_driver(node: u64) -> Option<String> {
    let major = ((node >> 8) & 0xfff) | ((node >> 32) & !0xfff);
    let minor = (node & 0xff) | ((node >> 12) & !0xff);
    let link = std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device/driver")).ok()?;
    Some(link.file_name()?.to_str()?.to_owned())
}

/// The loader glob matching the Mesa (or vendor) Vulkan driver manifest for
/// a kernel driver, when it is known.
fn vulkan_driver_glob(kernel_driver: &str) -> Option<&'static str> {
    Some(match kernel_driver {
        "i915" | "xe" => "*intel*",
        "amdgpu" | "radeon" => "*radeon*",
        "nouveau" => "*nouveau*",
        "nvidia" => "*nvidia*",
        "virtio_gpu" | "virtio-pci" => "*virtio*",
        "msm" => "*freedreno*",
        "panfrost" | "panthor" => "*panfrost*",
        "v3d" | "vc4" => "*broadcom*",
        "asahi" => "*asahi*",
        _ => return None,
    })
}

impl Device {
    /// Destroys images and buffers that were released while frames still
    /// used them, once those frames have completed. Call it when a frame's
    /// fence signals: without a next frame (an idle desktop) they would
    /// otherwise stay allocated. Never blocks.
    pub fn release_completed(&self) {
        self.inner.collect_garbage();
    }

    /// Releases the buffers of large uploads once none has happened for a
    /// few seconds, so an idle desktop keeps none. Returns when to call it
    /// again, or `None` when nothing is held. Call it between frames.
    pub fn trim_uploads(&self, now: Instant) -> Option<Instant> {
        let held = |slot: &Slot| {
            let staging = slot.staging.as_ref();
            staging.is_some_and(|staging| staging.size > STAGING_KEEP)
        };
        if !self.inner.slots.borrow().iter().any(held) {
            return None;
        }
        let at = self.inner.last_upload.get()? + STAGING_LIFETIME;
        if now < at {
            return Some(at);
        }
        self.inner.last_upload.set(None);
        self.inner.release_staging();
        self.inner.collect_garbage();
        None
    }

    /// Opens the GPU whose DRM primary or render node is `node` (a
    /// `dev_t`), or the best hardware GPU when `node` is `None`. Software
    /// rasterizers (llvmpipe) are only used when `allow_software` is set.
    pub fn open(node: Option<u64>, allow_software: bool) -> io::Result<Self> {
        let library = Library::load()?;
        let application = vk::ApplicationInfo {
            sType: vk::ST_APPLICATION_INFO,
            pNext: ptr::null(),
            pApplicationName: c"Crystal".as_ptr(),
            applicationVersion: 1,
            pEngineName: c"crystal-sys".as_ptr(),
            engineVersion: 1,
            apiVersion: vk::API_VERSION_1_3,
        };
        let create = vk::InstanceCreateInfo {
            sType: vk::ST_INSTANCE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            pApplicationInfo: &application,
            enabledLayerCount: 0,
            ppEnabledLayerNames: ptr::null(),
            enabledExtensionCount: 0,
            ppEnabledExtensionNames: ptr::null(),
        };
        let mut instance = ptr::null_mut();
        check(
            // SAFETY: valid create info; the loader fills `instance`.
            unsafe { (library.global.vkCreateInstance)(&create, ptr::null(), &mut instance) },
            "vkCreateInstance",
        )?;
        let gipa = library.get_instance_proc_addr;
        // SAFETY: resolved through the loader for this instance.
        let instance_fns =
            match unsafe { vk::InstanceFns::load(|name| gipa(instance, name.as_ptr())) } {
                Ok(fns) => fns,
                Err(missing) => {
                    // SAFETY: resolved through the loader for this instance;
                    // null when even this entry point is missing.
                    let destroy = unsafe { gipa(instance, c"vkDestroyInstance".as_ptr()) };
                    if !destroy.is_null() {
                        // SAFETY: the pointer is `vkDestroyInstance`, and
                        // nothing else was created from the instance.
                        unsafe {
                            let destroy = std::mem::transmute::<
                                *mut std::ffi::c_void,
                                unsafe extern "C" fn(vk::Instance, *const std::ffi::c_void),
                            >(destroy);
                            destroy(instance, ptr::null());
                        }
                    }
                    return Err(error(format_args!("missing {missing}")));
                }
            };
        let destroy_instance = |err: io::Error| {
            // SAFETY: nothing else was created from the instance yet.
            unsafe { (instance_fns.vkDestroyInstance)(instance, ptr::null()) };
            err
        };
        let candidate =
            Self::pick(&instance_fns, instance, node, allow_software).map_err(destroy_instance)?;
        Self::create(library, instance_fns, instance, candidate)
    }

    /// [`Self::open`] with only the driver the GPU needs: the Vulkan loader
    /// otherwise maps every installed driver for the instance's lifetime,
    /// and llvmpipe and RADV both bring all of LLVM (about 18 MiB resident)
    /// into a compositor that never uses it. When `node`'s kernel driver is
    /// known, only its Vulkan driver is loaded (`VK_LOADER_DRIVERS_SELECT`);
    /// software rasterizers are never loaded.
    ///
    /// The loader is steered through the process environment, which is
    /// only safe to change while no other thread runs. With other threads
    /// running, every installed driver is loaded instead, as by
    /// [`Self::open`]. Values the user set are respected and left alone.
    pub fn open_hardware(node: Option<u64>) -> io::Result<Self> {
        const DISABLE: &str = "VK_LOADER_DRIVERS_DISABLE";
        const SELECT: &str = "VK_LOADER_DRIVERS_SELECT";
        // Only this thread could start another, so the answer holds until
        // the environment is restored below.
        if !only_thread() {
            return Self::open(node, false);
        }
        let user_set = |name| std::env::var_os(name).is_some();
        let select = node
            .and_then(kernel_driver)
            .and_then(|driver| vulkan_driver_glob(&driver))
            .filter(|_| !user_set(SELECT) && !user_set(DISABLE));
        if let Some(glob) = select {
            // SAFETY: no other thread runs (checked above).
            unsafe { std::env::set_var(SELECT, glob) };
            let device = Self::open(node, false);
            // SAFETY: as above; children must not inherit the setting.
            unsafe { std::env::remove_var(SELECT) };
            if device.is_ok() {
                return device;
            }
            // The driver may be packaged under another name: retry with
            // every hardware driver.
        }
        if user_set(DISABLE) {
            return Self::open(node, false);
        }
        // SAFETY: no other thread runs (checked above).
        unsafe { std::env::set_var(DISABLE, "*lvp*,*swiftshader*") };
        let device = Self::open(node, false);
        // SAFETY: as above; children must not inherit the setting.
        unsafe { std::env::remove_var(DISABLE) };
        device
    }

    fn pick(
        fns: &vk::InstanceFns,
        instance: vk::Instance,
        node: Option<u64>,
        allow_software: bool,
    ) -> io::Result<Candidate> {
        let mut count = 0;
        // SAFETY: standard two-call enumeration into a sized vector.
        let devices = unsafe {
            check(
                (fns.vkEnumeratePhysicalDevices)(instance, &mut count, ptr::null_mut()),
                "vkEnumeratePhysicalDevices",
            )?;
            let mut devices = vec![ptr::null_mut(); count as usize];
            let result =
                (fns.vkEnumeratePhysicalDevices)(instance, &mut count, devices.as_mut_ptr());
            if result != vk::SUCCESS && result != vk::INCOMPLETE {
                return Err(error("vkEnumeratePhysicalDevices failed"));
            }
            devices.truncate(count as usize);
            devices
        };
        let mut best: Option<(u32, Candidate)> = None;
        for physical in devices {
            let Some(candidate) = Candidate::probe(fns, physical) else {
                continue;
            };
            let rank = match candidate.device_type {
                vk::DEVICE_TYPE_INTEGRATED | vk::DEVICE_TYPE_DISCRETE => 3,
                vk::DEVICE_TYPE_CPU if allow_software => 1,
                vk::DEVICE_TYPE_CPU => continue,
                _ => 2,
            };
            let matches = node.is_none_or(|node| {
                candidate.primary_node == Some(node) || candidate.render_node == Some(node)
            });
            if !matches {
                continue;
            }
            if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
                best = Some((rank, candidate));
            }
        }
        best.map(|(_, candidate)| candidate).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "vulkan: no GPU with Vulkan 1.3, dma-buf import/export, and DRM format modifiers",
            )
        })
    }

    fn create(
        library: Library,
        instance_fns: vk::InstanceFns,
        instance: vk::Instance,
        candidate: Candidate,
    ) -> io::Result<Self> {
        let priority = 1.0f32;
        let queue_info = vk::DeviceQueueCreateInfo {
            sType: vk::ST_DEVICE_QUEUE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            queueFamilyIndex: candidate.queue_family,
            queueCount: 1,
            pQueuePriorities: &priority,
        };
        let mut demote = vk::PhysicalDeviceShaderDemoteToHelperInvocationFeatures {
            sType: vk::ST_PHYSICAL_DEVICE_SHADER_DEMOTE_TO_HELPER_INVOCATION_FEATURES,
            pNext: ptr::null_mut(),
            shaderDemoteToHelperInvocation: 1,
        };
        let dynamic_rendering = vk::PhysicalDeviceDynamicRenderingFeatures {
            sType: vk::ST_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES,
            pNext: (&raw mut demote).cast(),
            dynamicRendering: 1,
        };
        let extensions: Vec<*const c_char> =
            DEVICE_EXTENSIONS.iter().map(|name| name.as_ptr()).collect();
        let info = vk::DeviceCreateInfo {
            sType: vk::ST_DEVICE_CREATE_INFO,
            pNext: (&raw const dynamic_rendering).cast(),
            flags: 0,
            queueCreateInfoCount: 1,
            pQueueCreateInfos: &queue_info,
            enabledLayerCount: 0,
            ppEnabledLayerNames: ptr::null(),
            enabledExtensionCount: extensions.len() as u32,
            ppEnabledExtensionNames: extensions.as_ptr(),
            pEnabledFeatures: ptr::null(),
        };
        let mut device = ptr::null_mut();
        // SAFETY: valid create info for a probed physical device.
        let created = unsafe {
            (instance_fns.vkCreateDevice)(candidate.physical, &info, ptr::null(), &mut device)
        };
        if created != vk::SUCCESS {
            // SAFETY: nothing else exists on the instance.
            unsafe { (instance_fns.vkDestroyInstance)(instance, ptr::null()) };
            return Err(error(format_args!("vkCreateDevice failed ({created})")));
        }
        let gdpa = instance_fns.vkGetDeviceProcAddr;
        // SAFETY: resolved for this device.
        let fns = match unsafe { vk::DeviceFns::load(|name| gdpa(device, name.as_ptr())) } {
            Ok(fns) => fns,
            Err(missing) => {
                // SAFETY: only the device and instance exist.
                unsafe {
                    let destroy = gdpa(device, c"vkDestroyDevice".as_ptr());
                    if !destroy.is_null() {
                        let destroy = std::mem::transmute::<
                            *mut c_void,
                            unsafe extern "C" fn(vk::Device, *const c_void),
                        >(destroy);
                        destroy(device, ptr::null());
                    }
                    (instance_fns.vkDestroyInstance)(instance, ptr::null());
                }
                return Err(error(format_args!("missing {missing}")));
            }
        };
        let mut queue = ptr::null_mut();
        // SAFETY: queue 0 of the family requested above.
        unsafe { (fns.vkGetDeviceQueue)(device, candidate.queue_family, 0, &mut queue) };
        // From here on, `Inner` owns every handle and destroys what exists.
        let inner = Inner {
            _library: library,
            instance_fns,
            fns,
            instance,
            physical: candidate.physical,
            device,
            queue,
            queue_family: candidate.queue_family,
            memory: candidate.memory,
            pool: 0,
            sampler: 0,
            set_layout: 0,
            pipeline_layout: 0,
            slots: RefCell::new(Vec::new()),
            next_slot: Cell::new(0),
            serial: Cell::new(1),
            recording: Cell::new(false),
            small_frames: Cell::new(0),
            last_upload: Cell::new(None),
            #[cfg(test)]
            fail_next_submit: Cell::new(false),
            garbage: RefCell::new(Vec::new()),
            name: candidate.name,
            primary_node: candidate.primary_node,
            render_node: candidate.render_node,
        };
        let mut inner = inner;
        Self::create_shared_objects(&mut inner)?;
        Ok(Self {
            inner: Rc::new(inner),
        })
    }

    fn create_shared_objects(inner: &mut Inner) -> io::Result<()> {
        let fns = &inner.fns;
        let device = inner.device;
        // SAFETY: valid create infos; every handle is stored in `inner`
        // immediately, so its Drop destroys whatever was created.
        unsafe {
            let pool_info = vk::CommandPoolCreateInfo {
                sType: vk::ST_COMMAND_POOL_CREATE_INFO,
                pNext: ptr::null(),
                flags: vk::POOL_RESET_COMMAND_BUFFER,
                queueFamilyIndex: inner.queue_family,
            };
            check(
                (fns.vkCreateCommandPool)(device, &pool_info, ptr::null(), &mut inner.pool),
                "vkCreateCommandPool",
            )?;
            let sampler_info = vk::SamplerCreateInfo {
                sType: vk::ST_SAMPLER_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                magFilter: vk::FILTER_LINEAR,
                minFilter: vk::FILTER_LINEAR,
                mipmapMode: 0,
                addressModeU: vk::ADDRESS_CLAMP_TO_EDGE,
                addressModeV: vk::ADDRESS_CLAMP_TO_EDGE,
                addressModeW: vk::ADDRESS_CLAMP_TO_EDGE,
                mipLodBias: 0.0,
                anisotropyEnable: 0,
                maxAnisotropy: 1.0,
                compareEnable: 0,
                compareOp: 0,
                minLod: 0.0,
                maxLod: 0.0,
                borderColor: 0,
                unnormalizedCoordinates: 0,
            };
            check(
                (fns.vkCreateSampler)(device, &sampler_info, ptr::null(), &mut inner.sampler),
                "vkCreateSampler",
            )?;
            let bindings = [0u32, 1].map(|binding| vk::DescriptorSetLayoutBinding {
                binding,
                descriptorType: vk::DESCRIPTOR_COMBINED_IMAGE_SAMPLER,
                descriptorCount: 1,
                stageFlags: vk::SHADER_STAGE_FRAGMENT,
                pImmutableSamplers: ptr::null(),
            });
            let set_info = vk::DescriptorSetLayoutCreateInfo {
                sType: vk::ST_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                pNext: ptr::null(),
                flags: vk::DESCRIPTOR_SET_LAYOUT_PUSH_DESCRIPTOR,
                bindingCount: bindings.len() as u32,
                pBindings: bindings.as_ptr(),
            };
            check(
                (fns.vkCreateDescriptorSetLayout)(
                    device,
                    &set_info,
                    ptr::null(),
                    &mut inner.set_layout,
                ),
                "vkCreateDescriptorSetLayout",
            )?;
            let range = vk::PushConstantRange {
                stageFlags: vk::SHADER_STAGE_VERTEX | vk::SHADER_STAGE_FRAGMENT,
                offset: 0,
                size: PUSH_BYTES as u32,
            };
            let layout_info = vk::PipelineLayoutCreateInfo {
                sType: vk::ST_PIPELINE_LAYOUT_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                setLayoutCount: 1,
                pSetLayouts: &inner.set_layout,
                pushConstantRangeCount: 1,
                pPushConstantRanges: &range,
            };
            check(
                (fns.vkCreatePipelineLayout)(
                    device,
                    &layout_info,
                    ptr::null(),
                    &mut inner.pipeline_layout,
                ),
                "vkCreatePipelineLayout",
            )?;
            let mut commands = [ptr::null_mut(); 2 * SLOTS];
            let allocate = vk::CommandBufferAllocateInfo {
                sType: vk::ST_COMMAND_BUFFER_ALLOCATE_INFO,
                pNext: ptr::null(),
                commandPool: inner.pool,
                level: 0,
                commandBufferCount: 2 * SLOTS as u32,
            };
            check(
                (fns.vkAllocateCommandBuffers)(device, &allocate, commands.as_mut_ptr()),
                "vkAllocateCommandBuffers",
            )?;
            let (commands, setups) = commands.split_at(SLOTS);
            for (&commands, &setup) in commands.iter().zip(setups) {
                let fence_info = vk::FenceCreateInfo {
                    sType: vk::ST_FENCE_CREATE_INFO,
                    pNext: ptr::null(),
                    flags: vk::FENCE_SIGNALED,
                };
                let mut fence = 0;
                check(
                    (fns.vkCreateFence)(device, &fence_info, ptr::null(), &mut fence),
                    "vkCreateFence",
                )?;
                let export = vk::ExportSemaphoreCreateInfo {
                    sType: vk::ST_EXPORT_SEMAPHORE_CREATE_INFO,
                    pNext: ptr::null(),
                    handleTypes: vk::SEMAPHORE_HANDLE_SYNC_FD,
                };
                let semaphore_info = vk::SemaphoreCreateInfo {
                    sType: vk::ST_SEMAPHORE_CREATE_INFO,
                    pNext: (&raw const export).cast(),
                    flags: 0,
                };
                let mut done = 0;
                let created =
                    (fns.vkCreateSemaphore)(device, &semaphore_info, ptr::null(), &mut done);
                if created != vk::SUCCESS {
                    (fns.vkDestroyFence)(device, fence, ptr::null());
                    return Err(error("vkCreateSemaphore failed"));
                }
                inner.slots.borrow_mut().push(Slot {
                    commands,
                    setup,
                    fence,
                    done,
                    staging: None,
                    waits: Vec::new(),
                    wait_stages: Vec::new(),
                    barriers: Vec::new(),
                    serial: 0,
                    in_flight: false,
                });
            }
        }
        Ok(())
    }

    /// The device name the driver reports.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The device's DRM primary node (`dev_t`), when it has one.
    pub fn primary_node(&self) -> Option<u64> {
        self.inner.primary_node
    }

    /// The device's DRM render node (`dev_t`), when it has one. Wayland
    /// clients render on this node.
    pub fn render_node(&self) -> Option<u64> {
        self.inner.render_node
    }

    fn modifier_properties(&self, format: Format) -> Vec<vk::DrmFormatModifierPropertiesEXT> {
        let fns = &self.inner.instance_fns;
        let mut list = vk::DrmFormatModifierPropertiesListEXT {
            sType: vk::ST_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
            pNext: ptr::null_mut(),
            drmFormatModifierCount: 0,
            pDrmFormatModifierProperties: ptr::null_mut(),
        };
        let mut properties = vk::FormatProperties2 {
            sType: vk::ST_FORMAT_PROPERTIES_2,
            pNext: (&raw mut list).cast(),
            formatProperties: vk::FormatProperties::default(),
        };
        // SAFETY: two-call query; the second call writes at most `count`.
        unsafe {
            (fns.vkGetPhysicalDeviceFormatProperties2)(
                self.inner.physical,
                vk_format(format),
                &mut properties,
            );
            let mut modifiers = vec![
                vk::DrmFormatModifierPropertiesEXT::default();
                list.drmFormatModifierCount as usize
            ];
            list.pDrmFormatModifierProperties = modifiers.as_mut_ptr();
            properties.pNext = (&raw mut list).cast();
            (fns.vkGetPhysicalDeviceFormatProperties2)(
                self.inner.physical,
                vk_format(format),
                &mut properties,
            );
            modifiers.truncate(list.drmFormatModifierCount as usize);
            modifiers
        }
    }

    /// Whether an image with `modifier` and `usage` can be imported (or
    /// exported) as a dma-buf.
    fn supports_external(&self, format: Format, modifier: u64, usage: u32, feature: u32) -> bool {
        let modifier_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT {
            sType: vk::ST_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
            pNext: ptr::null(),
            drmFormatModifier: modifier,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: ptr::null(),
        };
        let external_info = vk::PhysicalDeviceExternalImageFormatInfo {
            sType: vk::ST_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
            pNext: (&raw const modifier_info).cast(),
            handleType: vk::HANDLE_TYPE_DMA_BUF,
        };
        let info = vk::PhysicalDeviceImageFormatInfo2 {
            sType: vk::ST_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
            pNext: (&raw const external_info).cast(),
            format: vk_format(format),
            imageType: vk::IMAGE_TYPE_2D,
            tiling: vk::TILING_DRM_FORMAT_MODIFIER_EXT,
            usage,
            flags: 0,
        };
        let mut external = vk::ExternalImageFormatProperties {
            sType: vk::ST_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
            pNext: ptr::null_mut(),
            externalMemoryProperties: vk::ExternalMemoryProperties::default(),
        };
        let mut properties = vk::ImageFormatProperties2 {
            sType: vk::ST_IMAGE_FORMAT_PROPERTIES_2,
            pNext: (&raw mut external).cast(),
            imageFormatProperties: vk::ImageFormatProperties::default(),
        };
        // SAFETY: the chained structs live on this stack frame.
        let result = unsafe {
            (self
                .inner
                .instance_fns
                .vkGetPhysicalDeviceImageFormatProperties2)(
                self.inner.physical,
                &info,
                &mut properties,
            )
        };
        result == vk::SUCCESS
            && external.externalMemoryProperties.externalMemoryFeatures & feature != 0
    }

    /// Single-plane modifiers a client dma-buf of `format` may use to be
    /// sampled by this device (advertised through `zwp_linux_dmabuf_v1`).
    pub fn texture_modifiers(&self, format: Format) -> Vec<u64> {
        self.modifier_properties(format)
            .into_iter()
            .filter(|properties| {
                properties.drmFormatModifierPlaneCount == 1
                    && properties.drmFormatModifierTilingFeatures & vk::FEATURE_SAMPLED_IMAGE != 0
            })
            .map(|properties| properties.drmFormatModifier)
            .filter(|&modifier| {
                self.supports_external(
                    format,
                    modifier,
                    vk::USAGE_SAMPLED,
                    vk::EXTERNAL_MEMORY_FEATURE_IMPORTABLE,
                )
            })
            .collect()
    }

    /// Single-plane modifiers this device can render to, sample, and export
    /// for scan-out, in the driver's order.
    pub fn scanout_modifiers(&self, format: Format) -> Vec<u64> {
        let wanted = vk::FEATURE_SAMPLED_IMAGE | vk::FEATURE_COLOR_ATTACHMENT;
        self.modifier_properties(format)
            .into_iter()
            .filter(|properties| {
                properties.drmFormatModifierPlaneCount == 1
                    && properties.drmFormatModifierTilingFeatures & wanted == wanted
            })
            .map(|properties| properties.drmFormatModifier)
            .filter(|&modifier| {
                self.supports_external(
                    format,
                    modifier,
                    SCANOUT_USAGE,
                    vk::EXTERNAL_MEMORY_FEATURE_EXPORTABLE,
                )
            })
            .collect()
    }

    /// An image Crystal uploads to, renders into, and samples.
    pub fn create_image(&self, width: u32, height: u32, format: Format) -> io::Result<Image> {
        let info = image_info(
            width,
            height,
            format,
            vk::TILING_OPTIMAL,
            vk::USAGE_SAMPLED
                | vk::USAGE_TRANSFER_DST
                | vk::USAGE_TRANSFER_SRC
                | vk::USAGE_COLOR_ATTACHMENT,
            ptr::null(),
        );
        self.allocate_image(&info, format, None::<Export>, Ownership::Owned)
    }

    /// A render target the display can scan out: rendered with `modifier`
    /// (one of [`Self::scanout_modifiers`]) and exported as a dma-buf.
    pub fn create_scanout(
        &self,
        width: u32,
        height: u32,
        format: Format,
        modifier: u64,
    ) -> io::Result<(Image, Dmabuf)> {
        let image = with_scanout_info(width, height, format, modifier, |info| {
            self.allocate_image(info, format, Some(Export), Ownership::Foreign)
        })?;
        let fns = &self.inner.fns;
        let device = self.inner.device;
        let mut properties = vk::ImageDrmFormatModifierPropertiesEXT {
            sType: vk::ST_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
            pNext: ptr::null_mut(),
            drmFormatModifier: 0,
        };
        let subresource = vk::ImageSubresource {
            aspectMask: vk::ASPECT_MEMORY_PLANE_0,
            mipLevel: 0,
            arrayLayer: 0,
        };
        let mut layout = vk::SubresourceLayout::default();
        let get_fd = vk::MemoryGetFdInfoKHR {
            sType: vk::ST_MEMORY_GET_FD_INFO_KHR,
            pNext: ptr::null(),
            memory: image.memory,
            handleType: vk::HANDLE_TYPE_DMA_BUF,
        };
        let mut fd = -1;
        // SAFETY: queries on the image just created; the exported
        // descriptor is owned by the returned `Dmabuf`.
        unsafe {
            check(
                (fns.vkGetImageDrmFormatModifierPropertiesEXT)(
                    device,
                    image.state.image,
                    &mut properties,
                ),
                "vkGetImageDrmFormatModifierPropertiesEXT",
            )?;
            (fns.vkGetImageSubresourceLayout)(device, image.state.image, &subresource, &mut layout);
            check(
                (fns.vkGetMemoryFdKHR)(device, &get_fd, &mut fd),
                "vkGetMemoryFdKHR",
            )?;
            let fd = OwnedFd::from_raw_fd(fd);
            let dmabuf = Dmabuf {
                width,
                height,
                format,
                modifier: properties.drmFormatModifier,
                planes: vec![DmabufPlane {
                    fd,
                    offset: layout.offset as u32,
                    stride: layout.rowPitch as u32,
                }],
            };
            Ok((image, dmabuf))
        }
    }

    /// Imports a client's single-plane dma-buf for sampling. The client
    /// keeps writing to it between frames, so it is reacquired every frame.
    pub fn import_dmabuf(&self, dmabuf: &DmabufRef<'_>) -> io::Result<Image> {
        self.import_dmabuf_as(dmabuf, vk::USAGE_SAMPLED)
    }

    /// [`Self::import_dmabuf`] that [`Self::read_pixels_into`] may also
    /// read back (a capture of a client buffer on screen). Fails when the
    /// device cannot copy from the buffer's layout.
    pub fn import_dmabuf_readable(&self, dmabuf: &DmabufRef<'_>) -> io::Result<Image> {
        let usage = vk::USAGE_SAMPLED | vk::USAGE_TRANSFER_SRC;
        if !self.supports_external(
            dmabuf.format,
            dmabuf.modifier,
            usage,
            vk::EXTERNAL_MEMORY_FEATURE_IMPORTABLE,
        ) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "vulkan: the dma-buf's layout cannot be read back",
            ));
        }
        self.import_dmabuf_as(dmabuf, usage)
    }

    fn import_dmabuf_as(&self, dmabuf: &DmabufRef<'_>, usage: u32) -> io::Result<Image> {
        let [(fd, offset, stride)] = dmabuf.planes[..] else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "vulkan: multi-plane dma-buf",
            ));
        };
        let plane = vk::SubresourceLayout {
            offset: u64::from(offset),
            size: 0,
            rowPitch: u64::from(stride),
            arrayPitch: 0,
            depthPitch: 0,
        };
        let explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT {
            sType: vk::ST_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
            pNext: ptr::null(),
            drmFormatModifier: dmabuf.modifier,
            drmFormatModifierPlaneCount: 1,
            pPlaneLayouts: &plane,
        };
        let external = vk::ExternalMemoryImageCreateInfo {
            sType: vk::ST_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            pNext: (&raw const explicit).cast(),
            handleTypes: vk::HANDLE_TYPE_DMA_BUF,
        };
        let info = image_info(
            dmabuf.width,
            dmabuf.height,
            dmabuf.format,
            vk::TILING_DRM_FORMAT_MODIFIER_EXT,
            usage,
            (&raw const external).cast(),
        );
        // Vulkan takes ownership of the descriptor on success; give it a
        // duplicate so the caller's stays valid.
        // SAFETY: `fd` is a valid borrowed descriptor.
        let duplicate = unsafe { libc_dup(fd.as_raw_fd()) }?;
        self.allocate_image(
            &info,
            dmabuf.format,
            Some(Import(duplicate)),
            Ownership::Foreign,
        )
    }

    fn allocate_image(
        &self,
        info: &vk::ImageCreateInfo,
        format: Format,
        external: Option<impl ExternalMemory>,
        ownership: Ownership,
    ) -> io::Result<Image> {
        let inner = &self.inner;
        let fns = &inner.fns;
        let device = inner.device;
        let mut image = 0;
        // SAFETY: valid create infos; on any failure the partial objects are
        // destroyed before returning.
        unsafe {
            check(
                (fns.vkCreateImage)(device, info, ptr::null(), &mut image),
                "vkCreateImage",
            )?;
            let mut requirements = vk::MemoryRequirements::default();
            (fns.vkGetImageMemoryRequirements)(device, image, &mut requirements);
            let dedicated = vk::MemoryDedicatedAllocateInfo {
                sType: vk::ST_MEMORY_DEDICATED_ALLOCATE_INFO,
                pNext: ptr::null(),
                image,
                buffer: 0,
            };
            let mut memory = 0;
            let allocated = match external {
                Some(external) => external.allocate(inner, &requirements, &dedicated, &mut memory),
                None => inner
                    .memory_type(requirements.memoryTypeBits, vk::MEMORY_DEVICE_LOCAL)
                    .or_else(|_| inner.memory_type(requirements.memoryTypeBits, 0))
                    .and_then(|memory_type| {
                        let allocate = vk::MemoryAllocateInfo {
                            sType: vk::ST_MEMORY_ALLOCATE_INFO,
                            pNext: (&raw const dedicated).cast(),
                            allocationSize: requirements.size,
                            memoryTypeIndex: memory_type,
                        };
                        check(
                            (fns.vkAllocateMemory)(device, &allocate, ptr::null(), &mut memory),
                            "vkAllocateMemory",
                        )
                    }),
            };
            let bound = allocated.and_then(|()| {
                check(
                    (fns.vkBindImageMemory)(device, image, memory, 0),
                    "vkBindImageMemory",
                )
            });
            let mut view = 0;
            let viewed = bound.and_then(|()| {
                let view_info = vk::ImageViewCreateInfo {
                    sType: vk::ST_IMAGE_VIEW_CREATE_INFO,
                    pNext: ptr::null(),
                    flags: 0,
                    image,
                    viewType: vk::IMAGE_VIEW_TYPE_2D,
                    format: info.format,
                    components: vk::ComponentMapping::default(),
                    subresourceRange: color_range(),
                };
                check(
                    (fns.vkCreateImageView)(device, &view_info, ptr::null(), &mut view),
                    "vkCreateImageView",
                )
            });
            if let Err(err) = viewed {
                inner.destroy(&Garbage::Image {
                    image,
                    view,
                    memory,
                });
                return Err(err);
            }
            Ok(Image {
                inner: Rc::clone(&self.inner),
                state: Rc::new(ImageState {
                    image,
                    view,
                    width: info.extent.width,
                    height: info.extent.height,
                    layout: Cell::new(vk::LAYOUT_UNDEFINED),
                    ownership,
                    acquired: Cell::new(0),
                    initialized: Cell::new(false),
                    used: Cell::new(0),
                    staged: Cell::new(0),
                }),
                memory,
                format,
            })
        }
    }

    /// A pipeline drawing one four-vertex strip per draw with the given
    /// SPIR-V shaders into `B8G8R8A8` targets.
    pub fn create_pipeline(
        &self,
        vertex: &[u32],
        fragment: &[u32],
        blend: Blend,
    ) -> io::Result<Pipeline> {
        self.create_pipeline_for(vertex, fragment, blend, Format::Argb8888)
    }

    /// [`Self::create_pipeline`] for targets of `target`'s format (the HDR
    /// composition buffer and 10-bit scan-out).
    pub fn create_pipeline_for(
        &self,
        vertex: &[u32],
        fragment: &[u32],
        blend: Blend,
        target: Format,
    ) -> io::Result<Pipeline> {
        let inner = &self.inner;
        let fns = &inner.fns;
        let device = inner.device;
        let module = |code: &[u32]| -> io::Result<vk::ShaderModule> {
            let info = vk::ShaderModuleCreateInfo {
                sType: vk::ST_SHADER_MODULE_CREATE_INFO,
                pNext: ptr::null(),
                flags: 0,
                codeSize: std::mem::size_of_val(code),
                pCode: code.as_ptr(),
            };
            let mut module = 0;
            check(
                // SAFETY: the code slice outlives the call.
                unsafe { (fns.vkCreateShaderModule)(device, &info, ptr::null(), &mut module) },
                "vkCreateShaderModule",
            )?;
            Ok(module)
        };
        let vertex_module = module(vertex)?;
        let fragment_module = match module(fragment) {
            Ok(module) => module,
            Err(err) => {
                // SAFETY: created above and unused.
                unsafe { (fns.vkDestroyShaderModule)(device, vertex_module, ptr::null()) };
                return Err(err);
            }
        };
        let stages = [
            (vk::SHADER_STAGE_VERTEX, vertex_module),
            (vk::SHADER_STAGE_FRAGMENT, fragment_module),
        ]
        .map(|(stage, module)| vk::PipelineShaderStageCreateInfo {
            sType: vk::ST_PIPELINE_SHADER_STAGE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            stage,
            module,
            pName: c"main".as_ptr(),
            pSpecializationInfo: ptr::null(),
        });
        let vertex_input = vk::PipelineVertexInputStateCreateInfo {
            sType: vk::ST_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            vertexBindingDescriptionCount: 0,
            pVertexBindingDescriptions: ptr::null(),
            vertexAttributeDescriptionCount: 0,
            pVertexAttributeDescriptions: ptr::null(),
        };
        let assembly = vk::PipelineInputAssemblyStateCreateInfo {
            sType: vk::ST_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            topology: vk::TOPOLOGY_TRIANGLE_STRIP,
            primitiveRestartEnable: 0,
        };
        let viewport = vk::PipelineViewportStateCreateInfo {
            sType: vk::ST_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            viewportCount: 1,
            pViewports: ptr::null(),
            scissorCount: 1,
            pScissors: ptr::null(),
        };
        let raster = vk::PipelineRasterizationStateCreateInfo {
            sType: vk::ST_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            depthClampEnable: 0,
            rasterizerDiscardEnable: 0,
            polygonMode: 0,
            cullMode: 0,
            frontFace: 0,
            depthBiasEnable: 0,
            depthBiasConstantFactor: 0.0,
            depthBiasClamp: 0.0,
            depthBiasSlopeFactor: 0.0,
            lineWidth: 1.0,
        };
        let multisample = vk::PipelineMultisampleStateCreateInfo {
            sType: vk::ST_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            rasterizationSamples: 1,
            sampleShadingEnable: 0,
            minSampleShading: 0.0,
            pSampleMask: ptr::null(),
            alphaToCoverageEnable: 0,
            alphaToOneEnable: 0,
        };
        let attachment = match blend {
            Blend::Replace => vk::PipelineColorBlendAttachmentState {
                colorWriteMask: vk::COLOR_RGBA,
                ..Default::default()
            },
            Blend::Over => vk::PipelineColorBlendAttachmentState {
                blendEnable: 1,
                srcColorBlendFactor: vk::BLEND_ONE,
                dstColorBlendFactor: vk::BLEND_ONE_MINUS_SRC_ALPHA,
                colorBlendOp: 0,
                srcAlphaBlendFactor: vk::BLEND_ONE,
                dstAlphaBlendFactor: vk::BLEND_ONE_MINUS_SRC_ALPHA,
                alphaBlendOp: 0,
                colorWriteMask: vk::COLOR_RGBA,
            },
        };
        let color_blend = vk::PipelineColorBlendStateCreateInfo {
            sType: vk::ST_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            logicOpEnable: 0,
            logicOp: 0,
            attachmentCount: 1,
            pAttachments: &attachment,
            blendConstants: [0.0; 4],
        };
        let dynamic_states = [vk::DYNAMIC_VIEWPORT, vk::DYNAMIC_SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo {
            sType: vk::ST_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            pNext: ptr::null(),
            flags: 0,
            dynamicStateCount: 2,
            pDynamicStates: dynamic_states.as_ptr(),
        };
        let color_format = vk_format(target);
        let rendering = vk::PipelineRenderingCreateInfo {
            sType: vk::ST_PIPELINE_RENDERING_CREATE_INFO,
            pNext: ptr::null(),
            viewMask: 0,
            colorAttachmentCount: 1,
            pColorAttachmentFormats: &color_format,
            depthAttachmentFormat: 0,
            stencilAttachmentFormat: 0,
        };
        let info = vk::GraphicsPipelineCreateInfo {
            sType: vk::ST_GRAPHICS_PIPELINE_CREATE_INFO,
            pNext: (&raw const rendering).cast(),
            flags: 0,
            stageCount: 2,
            pStages: stages.as_ptr(),
            pVertexInputState: &vertex_input,
            pInputAssemblyState: &assembly,
            pTessellationState: ptr::null(),
            pViewportState: &viewport,
            pRasterizationState: &raster,
            pMultisampleState: &multisample,
            pDepthStencilState: ptr::null(),
            pColorBlendState: &color_blend,
            pDynamicState: &dynamic,
            layout: inner.pipeline_layout,
            renderPass: 0,
            subpass: 0,
            basePipelineHandle: 0,
            basePipelineIndex: -1,
        };
        let mut pipeline = 0;
        // SAFETY: every pointer refers to a local that outlives the call;
        // the shader modules are not needed after pipeline creation.
        let result = unsafe {
            let result =
                (fns.vkCreateGraphicsPipelines)(device, 0, 1, &info, ptr::null(), &mut pipeline);
            (fns.vkDestroyShaderModule)(device, vertex_module, ptr::null());
            (fns.vkDestroyShaderModule)(device, fragment_module, ptr::null());
            result
        };
        check(result, "vkCreateGraphicsPipelines")?;
        Ok(Pipeline {
            inner: Rc::clone(&self.inner),
            pipeline,
        })
    }

    /// Starts recording a frame. Waits (briefly, in practice not at all)
    /// for the frame that last used this slot of the ring.
    pub fn begin_frame(&self) -> io::Result<Frame> {
        let inner = &self.inner;
        if inner.recording.get() {
            return Err(error("a frame is already being recorded"));
        }
        let index = inner.next_slot.get();
        let (commands, setup, fence, in_flight) = {
            let slots = inner.slots.borrow();
            (
                slots[index].commands,
                slots[index].setup,
                slots[index].fence,
                slots[index].in_flight,
            )
        };
        // SAFETY: the fence and command buffer belong to this device; once
        // the fence has signalled the command buffer may be reset.
        unsafe {
            if in_flight {
                let waited = (inner.fns.vkWaitForFences)(inner.device, 1, &fence, 1, 2_000_000_000);
                if waited == vk::TIMEOUT {
                    return Err(error("a frame did not finish within 2 s"));
                }
                check(waited, "vkWaitForFences")?;
                inner.slots.borrow_mut()[index].in_flight = false;
            }
            check(
                (inner.fns.vkResetCommandBuffer)(commands, 0),
                "vkResetCommandBuffer",
            )?;
            check(
                (inner.fns.vkResetCommandBuffer)(setup, 0),
                "vkResetCommandBuffer",
            )?;
            let begin = vk::CommandBufferBeginInfo {
                sType: vk::ST_COMMAND_BUFFER_BEGIN_INFO,
                pNext: ptr::null(),
                flags: vk::BEGIN_ONE_TIME_SUBMIT,
                pInheritanceInfo: ptr::null(),
            };
            check(
                (inner.fns.vkBeginCommandBuffer)(commands, &begin),
                "vkBeginCommandBuffer",
            )?;
        }
        inner.next_slot.set((index + 1) % SLOTS);
        inner.collect_garbage();
        inner.recording.set(true);
        Ok(Frame {
            device: self.clone(),
            slot: index,
            commands,
            setup,
            setup_open: false,
            staged: Vec::new(),
            bound_pipeline: 0,
            bound_views: [0; 2],
            waits: 0,
            staging_used: 0,
            rendering: None,
            foreign: Vec::new(),
            commands_open: true,
            submitted: false,
        })
    }

    /// Reads an image back to the CPU, blocking until the GPU is done.
    /// For tests and diagnostics; frames never read back.
    pub fn read_pixels(&self, image: &Image) -> io::Result<Vec<u32>> {
        let mut pixels = Vec::new();
        self.read_pixels_into(image, &mut pixels)?;
        Ok(pixels)
    }

    /// [`Self::read_pixels`] into `pixels`, reusing its allocation: for a
    /// caller that reads back again and again (screen capture). `pixels`
    /// is left empty on error.
    pub fn read_pixels_into(&self, image: &Image, pixels: &mut Vec<u32>) -> io::Result<()> {
        pixels.clear();
        struct ReadbackGuard<'a> {
            inner: &'a Inner,
            staging: Option<Staging>,
            submitted: bool,
        }
        impl Drop for ReadbackGuard<'_> {
            fn drop(&mut self) {
                if let Some(staging) = self.staging.take() {
                    let item = Garbage::Buffer {
                        buffer: staging.buffer,
                        memory: staging.memory,
                    };
                    if self.submitted {
                        self.inner.defer(item);
                    } else {
                        // SAFETY: the buffer was never submitted to the GPU (or its
                        // fence has already signalled).
                        unsafe { self.inner.destroy(&item) };
                    }
                }
            }
        }

        if image.format().bytes_per_pixel() != 4 {
            return Err(error("read_pixels reads 32-bit images only"));
        }
        let (width, height) = (image.width(), image.height());
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "vulkan: readback size overflow",
                )
            })?;
        let mut guard = ReadbackGuard {
            inner: &self.inner,
            staging: Some(self.inner.create_buffer(bytes, vk::BUFFER_TRANSFER_DST)?),
            submitted: false,
        };
        let (vk_buffer, mapped) = {
            let staging = guard.staging.as_ref().expect("created above");
            (staging.buffer, staging.mapped)
        };
        let mut frame = self.begin_frame()?;
        frame.end_rendering();
        frame.transition(&image.state, vk::LAYOUT_TRANSFER_SRC);
        let region = vk::BufferImageCopy {
            bufferOffset: 0,
            bufferRowLength: width,
            bufferImageHeight: height,
            imageSubresource: color_layers(),
            imageOffset: vk::Offset3D::default(),
            imageExtent: vk::Extent3D {
                width,
                height,
                depth: 1,
            },
        };
        // SAFETY: the buffer is large enough for the whole image.
        unsafe {
            (self.inner.fns.vkCmdCopyImageToBuffer)(
                frame.commands,
                image.state.image,
                vk::LAYOUT_TRANSFER_SRC,
                vk_buffer,
                1,
                &region,
            );
        }
        let slot = frame.slot;
        let fence = self.inner.slots.borrow()[slot].fence;
        guard.submitted = true;
        drop(frame.submit()?);
        // SAFETY: wait for that frame, then read the coherent mapping.
        unsafe {
            check(
                (self.inner.fns.vkWaitForFences)(self.inner.device, 1, &fence, 1, 5_000_000_000),
                "vkWaitForFences",
            )?;
            self.inner.slots.borrow_mut()[slot].in_flight = false;
            pixels.extend_from_slice(std::slice::from_raw_parts(mapped.cast::<u32>(), bytes / 4));
        }
        guard.submitted = false;
        Ok(())
    }
}

const SCANOUT_USAGE: u32 = vk::USAGE_COLOR_ATTACHMENT | vk::USAGE_SAMPLED | vk::USAGE_TRANSFER_SRC;

/// The fence of everything still writing a dma-buf (a client's rendering),
/// as a sync_file, or `None` when nothing is writing it. Lets a reader wait
/// for implicitly synchronized producers without blocking.
pub fn read_fence(dmabuf: std::os::fd::BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> {
    #[repr(C)]
    struct ExportSyncFile {
        flags: u32,
        fd: i32,
    }
    const DMA_BUF_SYNC_READ: u32 = 1;
    const EXPORT_SYNC_FILE: usize = super::ffi::ioc(
        super::ffi::IOC_READ | super::ffi::IOC_WRITE,
        b'b',
        2,
        std::mem::size_of::<ExportSyncFile>(),
    );
    let mut request = ExportSyncFile {
        flags: DMA_BUF_SYNC_READ,
        fd: -1,
    };
    // SAFETY: `DMA_BUF_IOCTL_EXPORT_SYNC_FILE` reads and writes one `dma_buf_export_sync_file`,
    // which holds no pointer.
    unsafe { super::ffi::ioctl_ptr(dmabuf.as_raw_fd(), EXPORT_SYNC_FILE, &mut request) }?;
    // SAFETY: the kernel returned a fresh sync_file descriptor.
    Ok((request.fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(request.fd) }))
}

/// Attaches `sync_file` (this process's rendering) to a dma-buf as a
/// pending write, so a reader that waits on the buffer's implicit fence
/// (the compositor) waits for it. Kernels before 6.0 lack the ioctl.
pub fn write_fence(dmabuf: std::os::fd::BorrowedFd<'_>, sync_file: OwnedFd) -> io::Result<()> {
    #[repr(C)]
    struct ImportSyncFile {
        flags: u32,
        fd: i32,
    }
    const DMA_BUF_SYNC_WRITE: u32 = 2;
    const IMPORT_SYNC_FILE: usize = super::ffi::ioc(
        super::ffi::IOC_WRITE,
        b'b',
        3,
        std::mem::size_of::<ImportSyncFile>(),
    );
    let mut request = ImportSyncFile {
        flags: DMA_BUF_SYNC_WRITE,
        fd: sync_file.as_raw_fd(),
    };
    // The kernel takes its own reference; `sync_file` closes on return.
    // SAFETY: `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` reads one `dma_buf_import_sync_file`, which holds
    // no pointer.
    unsafe { super::ffi::ioctl_ptr(dmabuf.as_raw_fd(), IMPORT_SYNC_FILE, &mut request) }
}

/// A physical device that has everything Crystal needs.
struct Candidate {
    physical: vk::PhysicalDevice,
    device_type: u32,
    name: String,
    queue_family: u32,
    memory: vk::PhysicalDeviceMemoryProperties,
    primary_node: Option<u64>,
    render_node: Option<u64>,
}

impl Candidate {
    fn probe(fns: &vk::InstanceFns, physical: vk::PhysicalDevice) -> Option<Self> {
        // SAFETY: queries on an enumerated physical device into locals.
        unsafe {
            let mut count = 0;
            (fns.vkEnumerateDeviceExtensionProperties)(
                physical,
                ptr::null(),
                &mut count,
                ptr::null_mut(),
            );
            let mut extensions = Vec::with_capacity(count as usize);
            for _ in 0..count {
                extensions.push(vk::ExtensionProperties {
                    extensionName: [0; 256],
                    specVersion: 0,
                });
            }
            (fns.vkEnumerateDeviceExtensionProperties)(
                physical,
                ptr::null(),
                &mut count,
                extensions.as_mut_ptr(),
            );
            extensions.truncate(count as usize);
            let has = |wanted: &CStr| {
                extensions
                    .iter()
                    .any(|extension| CStr::from_ptr(extension.extensionName.as_ptr()) == wanted)
            };
            if !DEVICE_EXTENSIONS.iter().all(|name| has(name))
                || !has(c"VK_EXT_physical_device_drm")
            {
                return None;
            }
            let mut drm = vk::PhysicalDeviceDrmPropertiesEXT {
                sType: vk::ST_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT,
                pNext: ptr::null_mut(),
                hasPrimary: 0,
                hasRender: 0,
                primaryMajor: 0,
                primaryMinor: 0,
                renderMajor: 0,
                renderMinor: 0,
            };
            let mut properties = vk::PhysicalDeviceProperties2 {
                sType: vk::ST_PHYSICAL_DEVICE_PROPERTIES_2,
                pNext: (&raw mut drm).cast(),
                properties: std::mem::zeroed(),
            };
            (fns.vkGetPhysicalDeviceProperties2)(physical, &mut properties);
            if properties.properties.apiVersion < vk::API_VERSION_1_3 {
                return None;
            }
            let mut count = 0;
            (fns.vkGetPhysicalDeviceQueueFamilyProperties)(physical, &mut count, ptr::null_mut());
            let mut families = vec![vk::QueueFamilyProperties::default(); count as usize];
            (fns.vkGetPhysicalDeviceQueueFamilyProperties)(
                physical,
                &mut count,
                families.as_mut_ptr(),
            );
            let queue_family = families
                .iter()
                .position(|family| family.queueFlags & vk::QUEUE_GRAPHICS != 0)?
                as u32;
            let mut memory = std::mem::zeroed::<vk::PhysicalDeviceMemoryProperties>();
            (fns.vkGetPhysicalDeviceMemoryProperties)(physical, &mut memory);
            let name = CStr::from_ptr(properties.properties.deviceName.as_ptr())
                .to_string_lossy()
                .into_owned();
            Some(Self {
                physical,
                device_type: properties.properties.deviceType,
                name,
                queue_family,
                memory,
                primary_node: (drm.hasPrimary != 0)
                    .then(|| dev_t(drm.primaryMajor, drm.primaryMinor)),
                render_node: (drm.hasRender != 0).then(|| dev_t(drm.renderMajor, drm.renderMinor)),
            })
        }
    }
}

/// How an image's memory is created when it is shared with other devices.
trait ExternalMemory {
    /// # Safety
    /// `requirements` and `dedicated` describe the image being bound.
    unsafe fn allocate(
        self,
        inner: &Inner,
        requirements: &vk::MemoryRequirements,
        dedicated: &vk::MemoryDedicatedAllocateInfo,
        memory: &mut vk::DeviceMemory,
    ) -> io::Result<()>;
}

/// Allocates exportable memory.
struct Export;

impl ExternalMemory for Export {
    unsafe fn allocate(
        self,
        inner: &Inner,
        requirements: &vk::MemoryRequirements,
        dedicated: &vk::MemoryDedicatedAllocateInfo,
        memory: &mut vk::DeviceMemory,
    ) -> io::Result<()> {
        let export = vk::ExportMemoryAllocateInfo {
            sType: vk::ST_EXPORT_MEMORY_ALLOCATE_INFO,
            pNext: (dedicated as *const vk::MemoryDedicatedAllocateInfo).cast(),
            handleTypes: vk::HANDLE_TYPE_DMA_BUF,
        };
        let memory_type = inner
            .memory_type(requirements.memoryTypeBits, vk::MEMORY_DEVICE_LOCAL)
            .or_else(|_| inner.memory_type(requirements.memoryTypeBits, 0))?;
        let allocate = vk::MemoryAllocateInfo {
            sType: vk::ST_MEMORY_ALLOCATE_INFO,
            pNext: (&raw const export).cast(),
            allocationSize: requirements.size,
            memoryTypeIndex: memory_type,
        };
        // SAFETY: valid allocation chain on the caller's image.
        check(
            unsafe { (inner.fns.vkAllocateMemory)(inner.device, &allocate, ptr::null(), memory) },
            "vkAllocateMemory (export)",
        )
    }
}

/// Imports a dma-buf descriptor, which Vulkan owns on success.
struct Import(OwnedFd);

impl ExternalMemory for Import {
    unsafe fn allocate(
        self,
        inner: &Inner,
        requirements: &vk::MemoryRequirements,
        dedicated: &vk::MemoryDedicatedAllocateInfo,
        memory: &mut vk::DeviceMemory,
    ) -> io::Result<()> {
        let mut fd_properties = vk::MemoryFdPropertiesKHR {
            sType: vk::ST_MEMORY_FD_PROPERTIES_KHR,
            pNext: ptr::null_mut(),
            memoryTypeBits: 0,
        };
        check(
            // SAFETY: the descriptor is valid.
            unsafe {
                (inner.fns.vkGetMemoryFdPropertiesKHR)(
                    inner.device,
                    vk::HANDLE_TYPE_DMA_BUF,
                    self.0.as_raw_fd(),
                    &mut fd_properties,
                )
            },
            "vkGetMemoryFdPropertiesKHR",
        )?;
        // A client buffer smaller than the image would let the GPU read
        // past it; dma-bufs report their size through `lseek`.
        let mut file = std::fs::File::from(self.0);
        if std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0))? < requirements.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "vulkan: dma-buf smaller than its image",
            ));
        }
        let memory_type = inner.memory_type(
            requirements.memoryTypeBits & fd_properties.memoryTypeBits,
            0,
        )?;
        let fd = std::os::fd::IntoRawFd::into_raw_fd(file);
        let import = vk::ImportMemoryFdInfoKHR {
            sType: vk::ST_IMPORT_MEMORY_FD_INFO_KHR,
            pNext: (dedicated as *const vk::MemoryDedicatedAllocateInfo).cast(),
            handleType: vk::HANDLE_TYPE_DMA_BUF,
            fd,
        };
        let allocate = vk::MemoryAllocateInfo {
            sType: vk::ST_MEMORY_ALLOCATE_INFO,
            pNext: (&raw const import).cast(),
            allocationSize: requirements.size,
            memoryTypeIndex: memory_type,
        };
        // SAFETY: on success Vulkan owns `fd`; on failure it is ours to close.
        let result =
            unsafe { (inner.fns.vkAllocateMemory)(inner.device, &allocate, ptr::null(), memory) };
        if result != vk::SUCCESS {
            // SAFETY: the import failed, so the descriptor is still ours.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        check(result, "vkAllocateMemory (import)")
    }
}

/// Who owns an image between frames.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ownership {
    /// Only Crystal uses it.
    Owned,
    /// The display (scan-out) or a client (dma-buf) uses it between frames:
    /// each frame acquires it from the foreign queue family and releases it.
    Foreign,
}

/// The state of an image a frame tracks. Frames hold their own reference,
/// so dropping the [`Image`] mid-frame is harmless.
struct ImageState {
    image: vk::Image,
    view: vk::ImageView,
    width: u32,
    height: u32,
    layout: Cell<u32>,
    ownership: Ownership,
    /// Serial of the frame that acquired this foreign image, if any.
    acquired: Cell<u64>,
    /// A foreign image has been rendered into (or sampled) once, so its
    /// contents must be preserved from now on.
    initialized: Cell<bool>,
    /// Serial of the last frame whose main commands used this image.
    used: Cell<u64>,
    /// Serial of the last frame whose setup commands uploaded into it.
    staged: Cell<u64>,
}

/// A 2D image on the GPU.
pub struct Image {
    inner: Rc<Inner>,
    state: Rc<ImageState>,
    memory: vk::DeviceMemory,
    format: Format,
}

impl Image {
    pub fn width(&self) -> u32 {
        self.state.width
    }

    pub fn height(&self) -> u32 {
        self.state.height
    }

    pub fn format(&self) -> Format {
        self.format
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        self.inner.defer(Garbage::Image {
            image: self.state.image,
            view: self.state.view,
            memory: self.memory,
        });
    }
}

/// A compiled pipeline (see [`Device::create_pipeline`]).
pub struct Pipeline {
    inner: Rc<Inner>,
    pipeline: vk::Pipeline,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.inner.defer(Garbage::Pipeline(self.pipeline));
    }
}

struct Rendering {
    target: Rc<ImageState>,
    area: vk::Rect2D,
    /// The scissor set inside the pass; a suspended pass resumes with it.
    scissor: vk::Rect2D,
}

/// One frame being recorded. Images used by it may be dropped at any time:
/// their destruction waits for the GPU.
pub struct Frame {
    device: Device,
    slot: usize,
    commands: vk::CommandBuffer,
    /// Runs before `commands`: uploads into images the frame has not used
    /// yet, so no upload ends and reopens a rendering pass.
    setup: vk::CommandBuffer,
    setup_open: bool,
    /// Images uploaded in `setup` (with their layout before), made
    /// sampleable at its end.
    staged: Vec<(Rc<ImageState>, u32)>,
    /// The pipeline and textures the last draw bound (bindings persist
    /// across draws, so repeating them is skipped).
    bound_pipeline: vk::Pipeline,
    bound_views: [vk::ImageView; 2],
    /// Semaphores of this slot's pool the submit waits on.
    waits: usize,
    staging_used: usize,
    rendering: Option<Rendering>,
    /// Foreign images acquired this frame, released at submit.
    foreign: Vec<Rc<ImageState>>,
    /// Whether `commands` is still recording (`submit` ends it).
    commands_open: bool,
    submitted: bool,
}

/// Every stage and access: the barrier the scope of a layout cannot be
/// known for.
fn full_scope() -> (u32, u32) {
    (
        vk::STAGE_ALL_COMMANDS,
        vk::ACCESS_MEMORY_READ | vk::ACCESS_MEMORY_WRITE,
    )
}

/// The stage that last used an image left in `layout`, and the writes it
/// made (a read needs only the execution dependency). Every frame command
/// uses an image only in the layout made for that use: attachments render,
/// shader-read images are sampled by fragment shaders, transfer images are
/// copied.
fn source_scope(layout: u32) -> (u32, u32) {
    match layout {
        vk::LAYOUT_UNDEFINED => (vk::STAGE_TOP_OF_PIPE, 0),
        vk::LAYOUT_COLOR_ATTACHMENT => (
            vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
            vk::ACCESS_COLOR_ATTACHMENT_WRITE,
        ),
        vk::LAYOUT_SHADER_READ_ONLY => (vk::STAGE_FRAGMENT_SHADER, 0),
        vk::LAYOUT_TRANSFER_SRC => (vk::STAGE_TRANSFER, 0),
        vk::LAYOUT_TRANSFER_DST => (vk::STAGE_TRANSFER, vk::ACCESS_TRANSFER_WRITE),
        _ => full_scope(),
    }
}

/// The stage and accesses that use an image moved to `layout`.
fn destination_scope(layout: u32) -> (u32, u32) {
    match layout {
        vk::LAYOUT_COLOR_ATTACHMENT => (
            vk::STAGE_COLOR_ATTACHMENT_OUTPUT,
            vk::ACCESS_COLOR_ATTACHMENT_READ | vk::ACCESS_COLOR_ATTACHMENT_WRITE,
        ),
        vk::LAYOUT_SHADER_READ_ONLY => (vk::STAGE_FRAGMENT_SHADER, vk::ACCESS_SHADER_READ),
        vk::LAYOUT_TRANSFER_SRC => (vk::STAGE_TRANSFER, vk::ACCESS_TRANSFER_READ),
        vk::LAYOUT_TRANSFER_DST => (vk::STAGE_TRANSFER, vk::ACCESS_TRANSFER_WRITE),
        _ => full_scope(),
    }
}

impl Frame {
    fn inner(&self) -> &Inner {
        &self.device.inner
    }

    /// Moves `image` to `layout`, acquiring a foreign image from its owner on
    /// first use in this frame. Never called inside a rendering pass.
    fn transition(&mut self, image: &Rc<ImageState>, layout: u32) {
        let serial = self.inner().serial.get();
        image.used.set(serial);
        let (mut old, mut source_family, mut destination_family) = (
            image.layout.get(),
            vk::QUEUE_FAMILY_IGNORED,
            vk::QUEUE_FAMILY_IGNORED,
        );
        if image.ownership == Ownership::Foreign && image.acquired.get() != serial {
            old = if image.initialized.get() || layout == vk::LAYOUT_SHADER_READ_ONLY {
                vk::LAYOUT_GENERAL
            } else {
                vk::LAYOUT_UNDEFINED
            };
            source_family = vk::QUEUE_FAMILY_FOREIGN_EXT;
            destination_family = self.inner().queue_family;
            image.acquired.set(serial);
            image.initialized.set(true);
            self.foreign.push(Rc::clone(image));
        } else if old == layout {
            return;
        }
        self.barrier(image.image, old, layout, source_family, destination_family);
        image.layout.set(layout);
    }

    /// Records the layout transition of `image` from `old` to `new`. A
    /// transition inside this queue waits only for the stage that used the
    /// image in `old` and blocks only the stage that uses it in `new`; an
    /// acquire from or release to another owner (the display, a client)
    /// stays a full barrier, which also chains with the fragment-stage
    /// waits on client fences.
    fn barrier(
        &self,
        image: vk::Image,
        old: u32,
        new: u32,
        source_family: u32,
        destination_family: u32,
    ) {
        let ownership_transfer = source_family != destination_family;
        let ((src_stage, src_access), (dst_stage, dst_access)) = if ownership_transfer {
            (full_scope(), full_scope())
        } else {
            (source_scope(old), destination_scope(new))
        };
        let barrier = vk::ImageMemoryBarrier {
            sType: vk::ST_IMAGE_MEMORY_BARRIER,
            pNext: ptr::null(),
            srcAccessMask: src_access,
            dstAccessMask: dst_access,
            oldLayout: old,
            newLayout: new,
            srcQueueFamilyIndex: source_family,
            dstQueueFamilyIndex: destination_family,
            image,
            subresourceRange: color_range(),
        };
        // SAFETY: recording into this frame's command buffer.
        unsafe {
            (self.inner().fns.vkCmdPipelineBarrier)(
                self.commands,
                src_stage,
                dst_stage,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                1,
                &barrier,
            );
        }
    }

    fn end_rendering(&mut self) {
        if self.rendering.take().is_some() {
            // SAFETY: a rendering pass is open on this command buffer.
            unsafe { (self.inner().fns.vkCmdEndRendering)(self.commands) };
        }
    }

    fn begin_rendering(
        &mut self,
        target: &Rc<ImageState>,
        area: vk::Rect2D,
        clear: Option<[f32; 4]>,
    ) {
        self.transition(target, vk::LAYOUT_COLOR_ATTACHMENT);
        let attachment = vk::RenderingAttachmentInfo {
            sType: vk::ST_RENDERING_ATTACHMENT_INFO,
            pNext: ptr::null(),
            imageView: target.view,
            imageLayout: vk::LAYOUT_COLOR_ATTACHMENT,
            resolveMode: 0,
            resolveImageView: 0,
            resolveImageLayout: 0,
            loadOp: if clear.is_some() {
                vk::LOAD_OP_CLEAR
            } else {
                vk::LOAD_OP_LOAD
            },
            storeOp: vk::STORE_OP_STORE,
            clearValue: clear.unwrap_or_default(),
        };
        let info = vk::RenderingInfo {
            sType: vk::ST_RENDERING_INFO,
            pNext: ptr::null(),
            flags: 0,
            renderArea: area,
            layerCount: 1,
            viewMask: 0,
            colorAttachmentCount: 1,
            pColorAttachments: &attachment,
            pDepthAttachment: ptr::null(),
            pStencilAttachment: ptr::null(),
        };
        let viewport = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: target.width as f32,
            height: target.height as f32,
            minDepth: 0.0,
            maxDepth: 1.0,
        };
        // SAFETY: the target is in attachment layout; the structs are locals.
        unsafe {
            (self.inner().fns.vkCmdBeginRendering)(self.commands, &info);
            (self.inner().fns.vkCmdSetViewport)(self.commands, 0, 1, &viewport);
            (self.inner().fns.vkCmdSetScissor)(self.commands, 0, 1, &area);
        }
        self.rendering = Some(Rendering {
            target: Rc::clone(target),
            area,
            scissor: area,
        });
    }

    /// Copies `width × height` pixels from `pixels` (row stride `stride`
    /// pixels) into `image` at `(x, y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn upload(
        &mut self,
        image: &Image,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[u32],
        stride: usize,
    ) -> io::Result<()> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if image.format().bytes_per_pixel() != 4 {
            return Err(error("uploads go to 32-bit images only"));
        }
        let needed_pixels = (height as usize - 1)
            .checked_mul(stride)
            .and_then(|rows| rows.checked_add(width as usize));
        if x.checked_add(width).is_none_or(|end| end > image.width())
            || y.checked_add(height).is_none_or(|end| end > image.height())
            || needed_pixels.is_none_or(|needed| needed > pixels.len())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "vulkan: upload outside the image",
            ));
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|count| count.checked_mul(4))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "vulkan: upload size overflow")
            })?;
        let offset = self.ensure_staging(bytes)?;
        let (buffer, mapped) = {
            let slots = self.inner().slots.borrow();
            let staging = slots[self.slot].staging.as_ref().expect("ensured above");
            (staging.buffer, staging.mapped)
        };
        for row in 0..height as usize {
            let source = &pixels[row * stride..row * stride + width as usize];
            // SAFETY: the staging mapping holds `offset + bytes` bytes and
            // this slot's previous frame has finished with it.
            unsafe {
                ptr::copy_nonoverlapping(
                    source.as_ptr().cast::<u8>(),
                    mapped.add(offset + row * width as usize * 4),
                    width as usize * 4,
                );
            }
        }
        let region = vk::BufferImageCopy {
            bufferOffset: offset as u64,
            bufferRowLength: width,
            bufferImageHeight: height,
            imageSubresource: color_layers(),
            imageOffset: vk::Offset3D {
                x: x as i32,
                y: y as i32,
                z: 0,
            },
            imageExtent: vk::Extent3D {
                width,
                height,
                depth: 1,
            },
        };
        let serial = self.inner().serial.get();
        let state = &image.state;
        let commands = if state.ownership == Ownership::Owned && state.used.get() != serial {
            // Nothing in this frame sampled the image yet: copy in the setup
            // commands, which run first, and leave any rendering pass open.
            self.stage(state)?;
            self.setup
        } else {
            let resume = self.suspend();
            self.transition(state, vk::LAYOUT_TRANSFER_DST);
            self.end_upload_inline(resume, state, buffer, &region);
            return Ok(());
        };
        // SAFETY: the region lies inside both the buffer and the image,
        // which `stage` moved to transfer layout in the setup commands.
        unsafe {
            (self.inner().fns.vkCmdCopyBufferToImage)(
                commands,
                buffer,
                state.image,
                vk::LAYOUT_TRANSFER_DST,
                1,
                &region,
            );
        }
        Ok(())
    }

    /// Copies parts of the image `from` into `to`, another one like it. Runs
    /// before the frame's drawing, in order with its uploads. Returns
    /// `false`, having done nothing, if the frame already drew with either.
    pub fn copy_parts(
        &mut self,
        from: &Image,
        to: &Image,
        parts: &[CopiedPart],
    ) -> io::Result<bool> {
        let inside = |image: &Image, (x, y): (u32, u32), (width, height): (u32, u32)| {
            x.checked_add(width).is_some_and(|end| end <= image.width())
                && y.checked_add(height)
                    .is_some_and(|end| end <= image.height())
        };
        if Rc::ptr_eq(&from.state, &to.state)
            || from.format() != to.format()
            || !parts
                .iter()
                .all(|part| inside(from, part.from, part.size) && inside(to, part.to, part.size))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "vulkan: copy outside the image",
            ));
        }
        let serial = self.inner().serial.get();
        let source = &from.state;
        let ready =
            |state: &ImageState| state.ownership == Ownership::Owned && state.used.get() != serial;
        if !ready(source) || !ready(&to.state) || source.layout.get() == vk::LAYOUT_UNDEFINED {
            return Ok(false);
        }
        self.stage(&to.state)?;
        // Uploaded to earlier in this frame, or as the last frame left it;
        // it goes back to that.
        let layout = if source.staged.get() == serial {
            vk::LAYOUT_TRANSFER_DST
        } else {
            source.layout.get()
        };
        let regions: Vec<vk::ImageCopy> = parts
            .iter()
            .filter(|part| part.size.0 > 0 && part.size.1 > 0)
            .map(|part| {
                let offset = |(x, y): (u32, u32)| vk::Offset3D {
                    x: x as i32,
                    y: y as i32,
                    z: 0,
                };
                vk::ImageCopy {
                    srcSubresource: color_layers(),
                    srcOffset: offset(part.from),
                    dstSubresource: color_layers(),
                    dstOffset: offset(part.to),
                    extent: vk::Extent3D {
                        width: part.size.0,
                        height: part.size.1,
                        depth: 1,
                    },
                }
            })
            .collect();
        if regions.is_empty() {
            return Ok(true);
        }
        let read = (vk::STAGE_TRANSFER, vk::ACCESS_TRANSFER_READ);
        self.setup_barrier(
            source,
            (layout, vk::LAYOUT_TRANSFER_SRC),
            full_scope(),
            read,
        );
        // SAFETY: the parts were checked to lie inside both images, which
        // `stage` and the barrier moved to these layouts.
        unsafe {
            (self.inner().fns.vkCmdCopyImage)(
                self.setup,
                source.image,
                vk::LAYOUT_TRANSFER_SRC,
                to.state.image,
                vk::LAYOUT_TRANSFER_DST,
                regions.len() as u32,
                regions.as_ptr(),
            );
        }
        self.setup_barrier(
            source,
            (vk::LAYOUT_TRANSFER_SRC, layout),
            (vk::STAGE_TRANSFER, 0),
            full_scope(),
        );
        Ok(true)
    }

    /// Records a layout transition in the open setup commands.
    fn setup_barrier(
        &self,
        state: &ImageState,
        (old, new): (u32, u32),
        (src_stage, src_access): (u32, u32),
        (dst_stage, dst_access): (u32, u32),
    ) {
        let barrier = vk::ImageMemoryBarrier {
            sType: vk::ST_IMAGE_MEMORY_BARRIER,
            pNext: ptr::null(),
            srcAccessMask: src_access,
            dstAccessMask: dst_access,
            oldLayout: old,
            newLayout: new,
            srcQueueFamilyIndex: vk::QUEUE_FAMILY_IGNORED,
            dstQueueFamilyIndex: vk::QUEUE_FAMILY_IGNORED,
            image: state.image,
            subresourceRange: color_range(),
        };
        // SAFETY: recording into the open setup buffer.
        unsafe {
            (self.inner().fns.vkCmdPipelineBarrier)(
                self.setup,
                src_stage,
                dst_stage,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                1,
                &barrier,
            );
        }
    }

    fn end_upload_inline(
        &mut self,
        resume: Option<Rendering>,
        state: &Rc<ImageState>,
        buffer: vk::Buffer,
        region: &vk::BufferImageCopy,
    ) {
        // SAFETY: the region lies inside both the buffer and the image.
        unsafe {
            (self.inner().fns.vkCmdCopyBufferToImage)(
                self.commands,
                buffer,
                state.image,
                vk::LAYOUT_TRANSFER_DST,
                1,
                region,
            );
        }
        self.resume(resume);
    }

    /// Opens the setup commands if needed and moves `state` to transfer
    /// layout there. The main commands see it in shader-read layout: the
    /// setup commands end by putting it there.
    fn stage(&mut self, state: &Rc<ImageState>) -> io::Result<()> {
        let inner = Rc::clone(&self.device.inner);
        if !self.setup_open {
            let begin = vk::CommandBufferBeginInfo {
                sType: vk::ST_COMMAND_BUFFER_BEGIN_INFO,
                pNext: ptr::null(),
                flags: vk::BEGIN_ONE_TIME_SUBMIT,
                pInheritanceInfo: ptr::null(),
            };
            check(
                // SAFETY: the setup buffer was reset in `begin_frame`.
                unsafe { (inner.fns.vkBeginCommandBuffer)(self.setup, &begin) },
                "vkBeginCommandBuffer",
            )?;
            self.setup_open = true;
        }
        let serial = inner.serial.get();
        let (old, src_stage, src_access) = if state.staged.get() == serial {
            // A second copy into the same image: order it after the first.
            (
                vk::LAYOUT_TRANSFER_DST,
                vk::STAGE_TRANSFER,
                vk::ACCESS_TRANSFER_WRITE,
            )
        } else {
            // Earlier frames may still sample or render it.
            (
                state.layout.get(),
                vk::STAGE_ALL_COMMANDS,
                vk::ACCESS_MEMORY_READ | vk::ACCESS_MEMORY_WRITE,
            )
        };
        let barrier = vk::ImageMemoryBarrier {
            sType: vk::ST_IMAGE_MEMORY_BARRIER,
            pNext: ptr::null(),
            srcAccessMask: src_access,
            dstAccessMask: vk::ACCESS_TRANSFER_WRITE,
            oldLayout: old,
            newLayout: vk::LAYOUT_TRANSFER_DST,
            srcQueueFamilyIndex: vk::QUEUE_FAMILY_IGNORED,
            dstQueueFamilyIndex: vk::QUEUE_FAMILY_IGNORED,
            image: state.image,
            subresourceRange: color_range(),
        };
        // SAFETY: recording into the open setup buffer.
        unsafe {
            (inner.fns.vkCmdPipelineBarrier)(
                self.setup,
                src_stage,
                vk::STAGE_TRANSFER,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                1,
                &barrier,
            );
        }
        if state.staged.get() != serial {
            state.staged.set(serial);
            self.staged.push((Rc::clone(state), state.layout.get()));
            state.layout.set(vk::LAYOUT_SHADER_READ_ONLY);
        }
        Ok(())
    }

    /// Ends the setup commands with every staged image made sampleable, in
    /// one barrier. Returns whether there are setup commands to submit.
    fn close_setup(&mut self) -> io::Result<bool> {
        if !self.setup_open {
            return Ok(false);
        }
        self.setup_open = false;
        // `staged` stays until the submit succeeds, so a failed frame can
        // restore the images' layouts when it drops.
        let inner = Rc::clone(&self.device.inner);
        let mut slots = inner.slots.borrow_mut();
        let barriers = &mut slots[self.slot].barriers;
        barriers.clear();
        barriers.extend(self.staged.iter().map(|(state, _)| vk::ImageMemoryBarrier {
            sType: vk::ST_IMAGE_MEMORY_BARRIER,
            pNext: ptr::null(),
            srcAccessMask: vk::ACCESS_TRANSFER_WRITE,
            dstAccessMask: vk::ACCESS_SHADER_READ,
            oldLayout: vk::LAYOUT_TRANSFER_DST,
            newLayout: vk::LAYOUT_SHADER_READ_ONLY,
            srcQueueFamilyIndex: vk::QUEUE_FAMILY_IGNORED,
            dstQueueFamilyIndex: vk::QUEUE_FAMILY_IGNORED,
            image: state.image,
            subresourceRange: color_range(),
        }));
        // SAFETY: recording into the open setup buffer, then ending it.
        unsafe {
            (inner.fns.vkCmdPipelineBarrier)(
                self.setup,
                vk::STAGE_TRANSFER,
                vk::STAGE_ALL_COMMANDS,
                0,
                0,
                ptr::null(),
                0,
                ptr::null(),
                barriers.len() as u32,
                barriers.as_ptr(),
            );
            check(
                (inner.fns.vkEndCommandBuffer)(self.setup),
                "vkEndCommandBuffer",
            )?;
        }
        Ok(true)
    }

    fn ensure_staging(&mut self, bytes: usize) -> io::Result<usize> {
        let offset = self
            .staging_used
            .checked_next_multiple_of(16)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "vulkan: staging overflow")
            })?;
        let end = offset.checked_add(bytes).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "vulkan: staging overflow")
        })?;
        let inner = Rc::clone(&self.device.inner);
        let mut slots = inner.slots.borrow_mut();
        let slot = &mut slots[self.slot];
        if slot
            .staging
            .as_ref()
            .is_some_and(|staging| staging.size >= end)
        {
            self.staging_used = end;
            return Ok(offset);
        }
        // Room for everything staged so far, though this buffer only holds
        // `bytes`: the next frame with the same uploads then fits in one.
        let size = end
            .checked_next_power_of_two()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "vulkan: staging overflow"))?
            .max(1 << 20);
        let fresh = inner.create_buffer(size, vk::BUFFER_TRANSFER_SRC)?;
        if let Some(old) = slot.staging.replace(fresh) {
            if self.staging_used > 0 {
                // Earlier copies in this frame still read the old buffer.
                inner.defer(Garbage::Buffer {
                    buffer: old.buffer,
                    memory: old.memory,
                });
            } else {
                // SAFETY: this slot's previous frame has completed.
                unsafe {
                    inner.destroy(&Garbage::Buffer {
                        buffer: old.buffer,
                        memory: old.memory,
                    })
                };
            }
        }
        // The new buffer starts at offset 0; copies already recorded keep
        // reading the deferred old one.
        self.staging_used = bytes;
        Ok(0)
    }

    /// Ends the open rendering pass, returning it so it can be resumed.
    fn suspend(&mut self) -> Option<Rendering> {
        let rendering = self.rendering.take();
        if rendering.is_some() {
            // SAFETY: a rendering pass is open.
            unsafe { (self.inner().fns.vkCmdEndRendering)(self.commands) };
        }
        rendering
    }

    /// Reopens a pass closed for a layout transition. Its scissor (the
    /// damage clip) still applies: draws after the transition must not
    /// spill outside it.
    fn resume(&mut self, rendering: Option<Rendering>) {
        if let Some(rendering) = rendering {
            self.begin_rendering(&rendering.target, rendering.area, None);
            self.scissor_rect(rendering.scissor);
        }
    }

    /// Transitions `image` to shader-read layout (acquiring it from its
    /// foreign owner when needed) outside any rendering pass, so a later
    /// [`Self::draw`] that samples it does not have to suspend and resume.
    pub fn prepare_sample(&mut self, image: &Image) {
        if self.rendering.is_none() && self.needs_sampling_transition(image) {
            self.transition(&image.state, vk::LAYOUT_SHADER_READ_ONLY);
        }
    }

    /// Makes later draws target `target`, restricted to `area` (x, y,
    /// width, height). `clear` fills the area first; otherwise its contents
    /// are kept.
    pub fn render(&mut self, target: &Image, area: (i32, i32, u32, u32), clear: Option<[f32; 4]>) {
        self.end_rendering();
        let area = rect2d(&target.state, area);
        self.begin_rendering(&target.state, area, clear);
    }

    /// Limits following draws to a rectangle of the current target.
    pub fn scissor(&mut self, x: i32, y: i32, width: u32, height: u32) {
        let Some(rendering) = self.rendering.as_ref() else {
            return;
        };
        let rect = rect2d(&rendering.target, (x, y, width, height));
        self.scissor_rect(rect);
    }

    fn scissor_rect(&mut self, rect: vk::Rect2D) {
        let Some(rendering) = self.rendering.as_mut() else {
            return;
        };
        rendering.scissor = rect;
        // SAFETY: recording inside the rendering pass.
        unsafe { (self.inner().fns.vkCmdSetScissor)(self.commands, 0, 1, &rect) };
    }

    /// Draws one four-vertex strip with `pipeline`, sampling `textures`
    /// (bindings 0 and 1; one texture is bound to both) and passing `push`
    /// (at most [`PUSH_BYTES`]) as push constants.
    pub fn draw(&mut self, pipeline: &Pipeline, textures: &[&Image], push: &[u8]) {
        assert!(push.len() <= PUSH_BYTES && push.len().is_multiple_of(4));
        let needs_barrier = textures
            .iter()
            .any(|texture| self.needs_sampling_transition(texture));
        if needs_barrier {
            let resume = self.suspend();
            for texture in textures {
                self.transition(&texture.state, vk::LAYOUT_SHADER_READ_ONLY);
            }
            self.resume(resume);
        }
        if self.rendering.is_none() {
            return;
        }
        let serial = self.inner().serial.get();
        let mut views = [0; 2];
        for (binding, view) in views.iter_mut().enumerate() {
            if let Some(texture) = textures.get(binding).or(textures.first()) {
                texture.state.used.set(serial);
                *view = texture.state.view;
            }
        }
        let inner = Rc::clone(&self.device.inner);
        let images = views.map(|view| vk::DescriptorImageInfo {
            sampler: inner.sampler,
            imageView: view,
            imageLayout: vk::LAYOUT_SHADER_READ_ONLY,
        });
        let write = |binding: usize| vk::WriteDescriptorSet {
            sType: vk::ST_WRITE_DESCRIPTOR_SET,
            pNext: ptr::null(),
            dstSet: 0,
            dstBinding: binding as u32,
            dstArrayElement: 0,
            descriptorCount: 1,
            descriptorType: vk::DESCRIPTOR_COMBINED_IMAGE_SAMPLER,
            pImageInfo: &images[binding],
            pBufferInfo: ptr::null(),
            pTexelBufferView: ptr::null(),
        };
        // A pipeline without textures leaves the previous ones bound (it
        // never reads them); unchanged textures are not pushed again.
        let push_textures = views[0] != 0 && views != self.bound_views;
        // SAFETY: recording inside a rendering pass with images in
        // shader-read layout; all pointers are locals.
        unsafe {
            if self.bound_pipeline != pipeline.pipeline {
                (inner.fns.vkCmdBindPipeline)(
                    self.commands,
                    vk::BIND_POINT_GRAPHICS,
                    pipeline.pipeline,
                );
                self.bound_pipeline = pipeline.pipeline;
            }
            if push_textures {
                let writes = [write(0), write(1)];
                (inner.fns.vkCmdPushDescriptorSetKHR)(
                    self.commands,
                    vk::BIND_POINT_GRAPHICS,
                    inner.pipeline_layout,
                    0,
                    2,
                    writes.as_ptr(),
                );
                self.bound_views = views;
            }
            if !push.is_empty() {
                (inner.fns.vkCmdPushConstants)(
                    self.commands,
                    inner.pipeline_layout,
                    vk::SHADER_STAGE_VERTEX | vk::SHADER_STAGE_FRAGMENT,
                    0,
                    push.len() as u32,
                    push.as_ptr().cast(),
                );
            }
            (inner.fns.vkCmdDraw)(self.commands, 4, 1, 0, 0);
        }
    }

    /// Replaces the pixels of a rectangle of the current target with
    /// `color` (premultiplied RGBA), limited to the scissor.
    pub fn clear(&mut self, x: i32, y: i32, width: u32, height: u32, color: [f32; 4]) {
        let Some(rendering) = self.rendering.as_ref() else {
            return;
        };
        let rect = rect2d(&rendering.target, (x, y, width, height));
        let Some(rect) = intersect2d(rect, rendering.scissor) else {
            return;
        };
        let attachment = vk::ClearAttachment {
            aspectMask: vk::ASPECT_COLOR,
            colorAttachment: 0,
            clearValue: color,
        };
        let clear_rect = vk::ClearRect {
            rect,
            baseArrayLayer: 0,
            layerCount: 1,
        };
        // SAFETY: recording inside a rendering pass with one color
        // attachment; the rectangle lies inside its render area.
        unsafe {
            (self.inner().fns.vkCmdClearAttachments)(self.commands, 1, &attachment, 1, &clear_rect);
        }
    }

    fn needs_sampling_transition(&self, texture: &Image) -> bool {
        let state = &texture.state;
        state.layout.get() != vk::LAYOUT_SHADER_READ_ONLY
            || (state.ownership == Ownership::Foreign
                && state.acquired.get() != self.inner().serial.get())
    }

    /// Makes the GPU wait for `sync_file` (a client's rendering, say)
    /// before this frame's commands run. The CPU never waits.
    pub fn wait(&mut self, sync_file: OwnedFd) -> io::Result<()> {
        let inner = Rc::clone(&self.device.inner);
        let semaphore = {
            let mut slots = inner.slots.borrow_mut();
            let slot = &mut slots[self.slot];
            if self.waits == slot.waits.len() {
                let info = vk::SemaphoreCreateInfo {
                    sType: vk::ST_SEMAPHORE_CREATE_INFO,
                    pNext: ptr::null(),
                    flags: 0,
                };
                let mut semaphore = 0;
                check(
                    // SAFETY: valid create info.
                    unsafe {
                        (inner.fns.vkCreateSemaphore)(
                            inner.device,
                            &info,
                            ptr::null(),
                            &mut semaphore,
                        )
                    },
                    "vkCreateSemaphore",
                )?;
                slot.waits.push(semaphore);
            }
            slot.waits[self.waits]
        };
        let fd = std::os::fd::IntoRawFd::into_raw_fd(sync_file);
        let import = vk::ImportSemaphoreFdInfoKHR {
            sType: vk::ST_IMPORT_SEMAPHORE_FD_INFO_KHR,
            pNext: ptr::null(),
            semaphore,
            flags: vk::SEMAPHORE_IMPORT_TEMPORARY,
            handleType: vk::SEMAPHORE_HANDLE_SYNC_FD,
            fd,
        };
        // SAFETY: on success Vulkan owns `fd`; on failure it is ours.
        let result = unsafe { (inner.fns.vkImportSemaphoreFdKHR)(inner.device, &import) };
        if result != vk::SUCCESS {
            // SAFETY: the import failed, so the descriptor is still ours.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
            return Err(error(format_args!(
                "vkImportSemaphoreFdKHR failed ({result})"
            )));
        }
        self.waits += 1;
        Ok(())
    }

    /// Ends the frame and submits it. Returns a sync_file that becomes
    /// readable when the GPU has finished, or `None` if it already has.
    pub fn submit(mut self) -> io::Result<Option<OwnedFd>> {
        self.end_rendering();
        let inner = Rc::clone(&self.device.inner);
        // Hand foreign images back to the display or client. They stay in
        // `foreign` until the submit succeeds: a frame that fails drops,
        // and the drop forgets that they were acquired.
        for image in &self.foreign {
            self.barrier(
                image.image,
                image.layout.get(),
                vk::LAYOUT_GENERAL,
                inner.queue_family,
                vk::QUEUE_FAMILY_FOREIGN_EXT,
            );
            image.layout.set(vk::LAYOUT_GENERAL);
        }
        // Every error below leaves `submitted` false, so the drop resets
        // `recording` and the image state, and the next `begin_frame` works.
        let setup = self.close_setup()?;
        let wait_count = self.waits;
        let (fence, done, waits, wait_stages) = {
            let mut slots = inner.slots.borrow_mut();
            let slot = &mut slots[self.slot];
            // Wait before any command (including foreign queue-family acquire
            // barriers) touches client dma-bufs.
            slot.wait_stages.clear();
            slot.wait_stages.resize(wait_count, vk::STAGE_ALL_COMMANDS);
            // Neither vector changes until this frame is submitted: `wait`
            // took `self`, and the failure path below only replaces the
            // fence.
            (
                slot.fence,
                slot.done,
                slot.waits.as_ptr(),
                slot.wait_stages.as_ptr(),
            )
        };
        let command_buffers = [self.setup, self.commands];
        let command_buffers = if setup {
            &command_buffers[..]
        } else {
            &command_buffers[1..]
        };
        // SAFETY: the command buffer is complete; the fence was reset only
        // here, right before the submit that signals it.
        let fd = unsafe {
            self.commands_open = false;
            check(
                (inner.fns.vkEndCommandBuffer)(self.commands),
                "vkEndCommandBuffer",
            )?;
            check(
                (inner.fns.vkResetFences)(inner.device, 1, &fence),
                "vkResetFences",
            )?;
            let submit = vk::SubmitInfo {
                sType: vk::ST_SUBMIT_INFO,
                pNext: ptr::null(),
                waitSemaphoreCount: wait_count as u32,
                pWaitSemaphores: waits,
                pWaitDstStageMask: wait_stages,
                commandBufferCount: command_buffers.len() as u32,
                pCommandBuffers: command_buffers.as_ptr(),
                signalSemaphoreCount: 1,
                pSignalSemaphores: &done,
            };
            #[cfg(test)]
            let submitted = if inner.fail_next_submit.replace(false) {
                -2 // VK_ERROR_OUT_OF_DEVICE_MEMORY
            } else {
                (inner.fns.vkQueueSubmit)(inner.queue, 1, &submit, fence)
            };
            #[cfg(not(test))]
            let submitted = (inner.fns.vkQueueSubmit)(inner.queue, 1, &submit, fence);
            if submitted != vk::SUCCESS {
                // `fence` was reset above and will never be signalled; replace
                // it with a signalled fence so this slot does not wedge.
                let fence_info = vk::FenceCreateInfo {
                    sType: vk::ST_FENCE_CREATE_INFO,
                    pNext: ptr::null(),
                    flags: vk::FENCE_SIGNALED,
                };
                let mut replacement = 0;
                if (inner.fns.vkCreateFence)(
                    inner.device,
                    &fence_info,
                    ptr::null(),
                    &mut replacement,
                ) == vk::SUCCESS
                {
                    (inner.fns.vkDestroyFence)(inner.device, fence, ptr::null());
                    inner.slots.borrow_mut()[self.slot].fence = replacement;
                }
                check(submitted, "vkQueueSubmit")?;
            }
            // The GPU owns the frame now.
            self.submitted = true;
            self.foreign.clear();
            self.staged.clear();
            inner.recording.set(false);
            {
                let serial = inner.serial.get();
                let mut slots = inner.slots.borrow_mut();
                let slot = &mut slots[self.slot];
                slot.serial = serial;
                slot.in_flight = true;
                inner.serial.set(serial + 1);
            }
            let get_fd = vk::SemaphoreGetFdInfoKHR {
                sType: vk::ST_SEMAPHORE_GET_FD_INFO_KHR,
                pNext: ptr::null(),
                semaphore: done,
                handleType: vk::SEMAPHORE_HANDLE_SYNC_FD,
            };
            let mut fd = -1;
            check(
                (inner.fns.vkGetSemaphoreFdKHR)(inner.device, &get_fd, &mut fd),
                "vkGetSemaphoreFdKHR",
            )?;
            (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
        };
        // A run of frames that uploaded little ends a large upload: every
        // slot's oversized buffer goes once that slot's last frame
        // completes. One small frame is not enough, or uploads arriving
        // every other frame would reallocate their buffer each time.
        let small = if self.staging_used <= STAGING_KEEP {
            inner.small_frames.get().saturating_add(1)
        } else {
            let now = Instant::now();
            let steady = inner
                .last_upload
                .replace(Some(now))
                .is_some_and(|last| now.duration_since(last) <= STAGING_LIFETIME);
            if !steady {
                inner.release_staging();
            }
            0
        };
        inner.small_frames.set(small);
        if small >= STAGING_SMALL_FRAMES {
            inner.last_upload.set(None);
            inner.release_staging();
        }
        Ok(fd)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if self.submitted {
            return;
        }
        // An abandoned or failed frame: end the command buffer so the slot
        // can be reset next time. Nothing was submitted, so the fence stays
        // signalled (a failed submit replaced it with a signalled one). Foreign images were never handed back, so forget that
        // they were acquired.
        self.device.inner.recording.set(false);
        self.end_rendering();
        for image in self.foreign.drain(..) {
            image.acquired.set(0);
            image.layout.set(vk::LAYOUT_GENERAL);
        }
        // The setup commands never ran: staged images keep their layout.
        for (image, layout) in self.staged.drain(..) {
            image.layout.set(layout);
            image.staged.set(0);
        }
        if self.setup_open {
            // SAFETY: ending the open setup buffer.
            unsafe { (self.device.inner.fns.vkEndCommandBuffer)(self.setup) };
        }
        if self.commands_open {
            // SAFETY: ending an open command buffer.
            unsafe { (self.device.inner.fns.vkEndCommandBuffer)(self.commands) };
        }
    }
}

/// Runs `f` with the create info of an exportable scan-out image.
fn with_scanout_info<T>(
    width: u32,
    height: u32,
    format: Format,
    modifier: u64,
    f: impl FnOnce(&vk::ImageCreateInfo) -> T,
) -> T {
    let modifiers = [modifier];
    let list = vk::ImageDrmFormatModifierListCreateInfoEXT {
        sType: vk::ST_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
        pNext: ptr::null(),
        drmFormatModifierCount: 1,
        pDrmFormatModifiers: modifiers.as_ptr(),
    };
    let external = vk::ExternalMemoryImageCreateInfo {
        sType: vk::ST_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
        pNext: (&raw const list).cast(),
        handleTypes: vk::HANDLE_TYPE_DMA_BUF,
    };
    let info = image_info(
        width,
        height,
        format,
        vk::TILING_DRM_FORMAT_MODIFIER_EXT,
        SCANOUT_USAGE,
        (&raw const external).cast(),
    );
    f(&info)
}

fn vk_format(format: Format) -> u32 {
    match format {
        Format::Argb8888 | Format::Xrgb8888 => vk::FORMAT_B8G8R8A8_UNORM,
        Format::Abgr8888 | Format::Xbgr8888 => vk::FORMAT_R8G8B8A8_UNORM,
        Format::Argb2101010 | Format::Xrgb2101010 => vk::FORMAT_A2R10G10B10_UNORM_PACK32,
        Format::Abgr2101010 | Format::Xbgr2101010 => vk::FORMAT_A2B10G10R10_UNORM_PACK32,
        Format::Abgr16161616f | Format::Xbgr16161616f => vk::FORMAT_R16G16B16A16_SFLOAT,
    }
}

fn image_info(
    width: u32,
    height: u32,
    format: Format,
    tiling: u32,
    usage: u32,
    next: *const c_void,
) -> vk::ImageCreateInfo {
    vk::ImageCreateInfo {
        sType: vk::ST_IMAGE_CREATE_INFO,
        pNext: next,
        flags: 0,
        imageType: vk::IMAGE_TYPE_2D,
        format: vk_format(format),
        extent: vk::Extent3D {
            width: width.max(1),
            height: height.max(1),
            depth: 1,
        },
        mipLevels: 1,
        arrayLayers: 1,
        samples: 1,
        tiling,
        usage,
        sharingMode: 0,
        queueFamilyIndexCount: 0,
        pQueueFamilyIndices: ptr::null(),
        initialLayout: vk::LAYOUT_UNDEFINED,
    }
}

fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspectMask: vk::ASPECT_COLOR,
        baseMipLevel: 0,
        levelCount: 1,
        baseArrayLayer: 0,
        layerCount: 1,
    }
}

fn color_layers() -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers {
        aspectMask: vk::ASPECT_COLOR,
        mipLevel: 0,
        baseArrayLayer: 0,
        layerCount: 1,
    }
}

fn rect2d(target: &ImageState, (x, y, width, height): (i32, i32, u32, u32)) -> vk::Rect2D {
    let max_x = i64::from(target.width.min(i32::MAX as u32));
    let max_y = i64::from(target.height.min(i32::MAX as u32));
    let x0 = i64::from(x).clamp(0, max_x);
    let y0 = i64::from(y).clamp(0, max_y);
    let x1 = (i64::from(x) + i64::from(width)).clamp(0, max_x);
    let y1 = (i64::from(y) + i64::from(height)).clamp(0, max_y);
    vk::Rect2D {
        offset: vk::Offset2D {
            x: x0 as i32,
            y: y0 as i32,
        },
        extent: vk::Extent2D {
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        },
    }
}

fn intersect2d(a: vk::Rect2D, b: vk::Rect2D) -> Option<vk::Rect2D> {
    let x0 = i64::from(a.offset.x).max(i64::from(b.offset.x));
    let y0 = i64::from(a.offset.y).max(i64::from(b.offset.y));
    let x1 = (i64::from(a.offset.x) + i64::from(a.extent.width))
        .min(i64::from(b.offset.x) + i64::from(b.extent.width));
    let y1 = (i64::from(a.offset.y) + i64::from(a.extent.height))
        .min(i64::from(b.offset.y) + i64::from(b.extent.height));
    (x1 > x0 && y1 > y0).then(|| vk::Rect2D {
        offset: vk::Offset2D {
            x: x0 as i32,
            y: y0 as i32,
        },
        extent: vk::Extent2D {
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        },
    })
}

/// `dup(2)` with close-on-exec.
///
/// # Safety
/// `fd` must be an open descriptor.
unsafe fn libc_dup(fd: i32) -> io::Result<OwnedFd> {
    // SAFETY: fcntl on an open descriptor.
    let duplicate = unsafe { super::ffi::fcntl(fd, super::ffi::F_DUPFD_CLOEXEC, 0) }?;
    // SAFETY: a fresh descriptor we own.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicate) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Option<Device> {
        match Device::open(None, true) {
            Ok(device) => Some(device),
            Err(err) => {
                eprintln!("skipping: {err}");
                None
            }
        }
    }

    #[test]
    fn large_uploads_and_dropped_images_are_freed_without_another_frame() {
        let Some(device) = device() else {
            return;
        };
        let wait = |fence: Option<OwnedFd>| {
            if let Some(fence) = fence {
                let mut fds = [crate::poll::PollFd::readable(std::os::fd::AsFd::as_fd(
                    &fence,
                ))];
                crate::poll::wait(&mut fds, None).unwrap();
            }
        };
        let (width, height) = (1024, 1024);
        let pixels = vec![0xff11_2233u32; width as usize * height as usize];
        let image = device
            .create_image(width, height, Format::Argb8888)
            .unwrap();
        let upload = |image: &Image, size: (u32, u32), pixels: &[u32]| {
            let mut frame = device.begin_frame().unwrap();
            frame
                .upload(image, 0, 0, size.0, size.1, pixels, size.0 as usize)
                .unwrap();
            wait(frame.submit().unwrap());
            device.release_completed();
        };
        // A lone large upload keeps nothing and needs no deadline.
        upload(&image, (width, height), &pixels);
        assert!(
            device
                .inner
                .slots
                .borrow()
                .iter()
                .all(|slot| slot.staging.is_none())
        );
        assert_eq!(device.trim_uploads(Instant::now()), None);
        upload(&image, (width, height), &pixels);
        assert!(device.inner.slots.borrow().iter().any(|slot| {
            slot.staging
                .as_ref()
                .is_some_and(|staging| staging.size > STAGING_KEEP)
        }));
        // Alternating small frames keep the buffer of steady uploads.
        wait(device.begin_frame().unwrap().submit().unwrap());
        device.release_completed();
        assert!(
            device
                .inner
                .slots
                .borrow()
                .iter()
                .any(|slot| slot.staging.is_some())
        );
        // A run of frames that upload nothing ends the large upload.
        for _ in 1..STAGING_SMALL_FRAMES {
            wait(device.begin_frame().unwrap().submit().unwrap());
        }
        device.release_completed();
        assert!(
            device
                .inner
                .slots
                .borrow()
                .iter()
                .all(|slot| slot.staging.is_none())
        );
        // Without more frames, the deadline ends it; until then the buffer
        // is kept, however large, so steady uploads allocate nothing.
        let (width, height) = (2048, 1024);
        let pixels = vec![0xff11_2233u32; width as usize * height as usize];
        let large = device
            .create_image(width, height, Format::Argb8888)
            .unwrap();
        upload(&large, (width, height), &pixels);
        upload(&large, (width, height), &pixels);
        let held = || {
            let slots = device.inner.slots.borrow();
            slots.iter().any(|slot| slot.staging.is_some())
        };
        let due = device.trim_uploads(Instant::now()).unwrap();
        assert!(held());
        assert_eq!(device.trim_uploads(due), None);
        assert!(!held());
        assert_eq!(device.trim_uploads(due), None);
        drop(large);
        device.release_completed();
        // An image dropped between frames goes once submitted frames are done.
        drop(image);
        device.release_completed();
        assert!(device.inner.garbage.borrow().is_empty());
    }

    /// Reading back into a buffer keeps its allocation and replaces its
    /// contents.
    #[test]
    fn read_back_reuses_the_callers_buffer() {
        let Some(device) = device() else {
            return;
        };
        let image = device.create_image(8, 8, Format::Argb8888).unwrap();
        let pixels = vec![0xff12_3456; 64];
        let mut frame = device.begin_frame().unwrap();
        frame.upload(&image, 0, 0, 8, 8, &pixels, 8).unwrap();
        drop(frame.submit().unwrap());
        let mut read = vec![7; 100];
        let buffer = read.as_ptr();
        device.read_pixels_into(&image, &mut read).unwrap();
        assert_eq!(read, pixels);
        assert_eq!(read.as_ptr(), buffer, "the buffer was reallocated");
    }

    /// A failed submit leaves nothing stuck: the next frame records, and an
    /// upload that never ran is uploaded again.
    #[test]
    fn a_failed_submit_does_not_wedge_the_renderer() {
        let Some(device) = device() else {
            return;
        };
        let image = device.create_image(8, 8, Format::Argb8888).unwrap();
        let pixels = vec![0xff12_3456; 64];
        let mut frame = device.begin_frame().unwrap();
        frame.upload(&image, 0, 0, 8, 8, &pixels, 8).unwrap();
        device.inner.fail_next_submit.set(true);
        assert!(frame.submit().is_err());
        assert!(!device.inner.recording.get());
        assert_eq!(image.state.layout.get(), vk::LAYOUT_UNDEFINED);
        for _ in 0..SLOTS + 1 {
            let mut frame = device.begin_frame().unwrap();
            frame.upload(&image, 0, 0, 8, 8, &pixels, 8).unwrap();
            drop(frame.submit().unwrap());
        }
        assert_eq!(device.read_pixels(&image).unwrap(), pixels);
    }

    #[test]
    fn uploads_round_trip_through_the_gpu() {
        let Some(device) = device() else {
            return;
        };
        let image = device.create_image(37, 21, Format::Argb8888).unwrap();
        let pixels: Vec<u32> = (0..37 * 21).map(|i| 0xff00_0000 | (i * 977)).collect();
        let mut frame = device.begin_frame().unwrap();
        frame.upload(&image, 0, 0, 37, 21, &pixels, 37).unwrap();
        // A partial update keeps the rest.
        frame.upload(&image, 5, 3, 2, 2, &[1, 2, 3, 4], 2).unwrap();
        drop(frame.submit().unwrap());
        let read = device.read_pixels(&image).unwrap();
        let mut expected = pixels.clone();
        expected[3 * 37 + 5] = 1;
        expected[3 * 37 + 6] = 2;
        expected[4 * 37 + 5] = 3;
        expected[4 * 37 + 6] = 4;
        assert_eq!(read, expected);
        eprintln!(
            "{}: render node {:?}, scan-out modifiers {:x?}, texture modifiers {:x?}",
            device.name(),
            device.render_node(),
            device.scanout_modifiers(Format::Xrgb8888),
            device.texture_modifiers(Format::Argb8888)
        );
    }

    #[test]
    fn parts_copy_between_images() {
        let Some(device) = device() else {
            return;
        };
        let (w, h) = (70u32, 50u32);
        let mut front = device.create_image(w, h, Format::Argb8888).unwrap();
        let mut back = device.create_image(w, h, Format::Argb8888).unwrap();
        let mut expected: Vec<u32> = (0..w * h).map(|i| 0xff00_0000 | (i * 977)).collect();
        let mut frame = device.begin_frame().unwrap();
        frame
            .upload(&front, 0, 0, w, h, &expected, w as usize)
            .unwrap();
        // Rows 10 to 40 move up, first in the frame that uploaded them; the
        // others stay. An upload after the copy lands on top.
        for step in 0..4u32 {
            let whole_rows = |from, to, rows| CopiedPart {
                from: (0, from),
                to: (0, to),
                size: (w, rows),
            };
            let parts = [
                whole_rows(0, 0, 10),
                whole_rows(13, 10, 27),
                whole_rows(37, 37, 3),
                whole_rows(40, 40, 10),
            ];
            assert!(frame.copy_parts(&front, &back, &parts).unwrap());
            frame.upload(&back, 5, 20, 2, 1, &[step, 7], 2).unwrap();
            std::mem::swap(&mut front, &mut back);
            if step % 2 == 1 {
                drop(frame.submit().unwrap());
                frame = device.begin_frame().unwrap();
            }
            let width = w as usize;
            expected.copy_within(13 * width..40 * width, 10 * width);
            expected[20 * width + 5] = step;
            expected[20 * width + 6] = 7;
        }
        drop(frame);
        assert!(device.read_pixels(&front).unwrap() == expected);

        let mut frame = device.begin_frame().unwrap();
        let outside = CopiedPart {
            from: (0, 0),
            to: (0, 1),
            size: (w, h),
        };
        assert!(frame.copy_parts(&front, &back, &[outside]).is_err());
        assert!(frame.copy_parts(&front, &front, &[]).is_err());
    }

    #[test]
    fn exports_scanout_images_as_dmabufs() {
        let Some(device) = device() else {
            return;
        };
        let Some(&modifier) = device.scanout_modifiers(Format::Xrgb8888).first() else {
            return;
        };
        let (image, dmabuf) = device
            .create_scanout(64, 32, Format::Xrgb8888, modifier)
            .unwrap();
        assert_eq!(dmabuf.planes.len(), 1);
        assert!(dmabuf.planes[0].stride >= 64 * 4);
        // The exported memory imports back as a texture.
        let texture = device.import_dmabuf(&dmabuf.borrow()).unwrap();
        assert_eq!((texture.width(), texture.height()), (64, 32));
        drop(image);
    }

    #[test]
    fn begin_frame_rejects_reentry_and_upload_handles_overflow_and_realloc() {
        // `rect2d` and `intersect2d` must not overflow on extreme coordinates.
        let dummy = ImageState {
            image: 0,
            view: 0,
            width: 100,
            height: 100,
            layout: Cell::new(0),
            ownership: Ownership::Owned,
            acquired: Cell::new(0),
            initialized: Cell::new(false),
            used: Cell::new(0),
            staged: Cell::new(0),
        };
        let r = rect2d(&dummy, (10, 20, u32::MAX, u32::MAX));
        assert_eq!(
            (r.offset.x, r.offset.y, r.extent.width, r.extent.height),
            (10, 20, 90, 80)
        );
        let clipped = intersect2d(
            vk::Rect2D {
                offset: vk::Offset2D {
                    x: i32::MAX - 5,
                    y: 0,
                },
                extent: vk::Extent2D {
                    width: u32::MAX,
                    height: 10,
                },
            },
            vk::Rect2D {
                offset: vk::Offset2D {
                    x: i32::MAX - 2,
                    y: 0,
                },
                extent: vk::Extent2D {
                    width: 100,
                    height: 10,
                },
            },
        )
        .unwrap();
        assert_eq!(
            (clipped.offset.x, clipped.extent.width),
            (i32::MAX - 2, 100)
        );

        let Some(device) = device() else {
            return;
        };
        let mut frame = device.begin_frame().unwrap();
        assert!(device.begin_frame().is_err());

        let image = device.create_image(512, 384, Format::Argb8888).unwrap();
        // Overflowing coordinates/stride are rejected without panicking.
        assert!(frame.upload(&image, u32::MAX, 0, 1, 1, &[0], 1).is_err());
        assert!(
            frame
                .upload(&image, 0, 0, 2, 2, &[0; 4], usize::MAX)
                .is_err()
        );

        // Two 768 KiB uploads in one frame: the second triggers a staging
        // reallocation with room for both.
        let first = vec![0xff11_2233u32; 512 * 384];
        let second = vec![0xff44_5566u32; 512 * 384];
        let image2 = device.create_image(512, 384, Format::Argb8888).unwrap();
        frame.upload(&image, 0, 0, 512, 384, &first, 512).unwrap();
        frame.upload(&image2, 0, 0, 512, 384, &second, 512).unwrap();
        assert_eq!(
            device.inner.slots.borrow()[frame.slot]
                .staging
                .as_ref()
                .map(|s| s.size),
            Some(2 << 20)
        );
        drop(frame.submit().unwrap());
        assert_eq!(device.read_pixels(&image).unwrap(), first);
        assert_eq!(device.read_pixels(&image2).unwrap(), second);

        // Once each slot has grown, the same uploads reallocate nothing.
        let staging = |slot: usize| {
            device.inner.slots.borrow()[slot]
                .staging
                .as_ref()
                .map(|s| s.buffer)
        };
        for round in 0..3 {
            for _ in 0..SLOTS {
                let mut frame = device.begin_frame().unwrap();
                let before = staging(frame.slot);
                frame.upload(&image, 0, 0, 512, 384, &first, 512).unwrap();
                frame.upload(&image2, 0, 0, 512, 384, &second, 512).unwrap();
                if round > 0 {
                    assert_eq!(staging(frame.slot), before);
                }
                drop(frame.submit().unwrap());
            }
        }
    }
}

#[cfg(test)]
mod scanout_tests {
    use super::*;
    use crate::linux::drm::Card;

    /// A Vulkan scan-out image becomes a KMS framebuffer (needs no DRM
    /// master, so it runs inside a graphical session too).
    #[test]
    fn scanout_images_register_as_kms_framebuffers() {
        let Some(card) = (0..8).find_map(|index| {
            Card::open(std::path::Path::new(&format!("/dev/dri/card{index}"))).ok()
        }) else {
            eprintln!("skipping: no DRM card");
            return;
        };
        let device = match card
            .device_number()
            .and_then(|node| Device::open(Some(node), false))
        {
            Ok(device) => device,
            Err(err) => {
                eprintln!("skipping: {err}");
                return;
            }
        };
        let mut registered = 0;
        for modifier in device.scanout_modifiers(Format::Xrgb8888) {
            let (_image, dmabuf) = device
                .create_scanout(256, 128, Format::Xrgb8888, modifier)
                .unwrap();
            match card.import_framebuffer(&dmabuf.borrow()) {
                Ok(framebuffer) => {
                    registered += 1;
                    card.destroy_framebuffer(framebuffer);
                }
                Err(err) => eprintln!("modifier {modifier:#x}: {err}"),
            }
        }
        assert!(registered > 0, "no scan-out modifier was accepted by KMS");
    }
}
