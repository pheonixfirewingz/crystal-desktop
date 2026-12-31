//! Hand-written Vulkan 1.3 ABI (x86_64) for the subset `gpu` uses, loaded
//! from `libvulkan.so.1` at run time. Nothing outside `crate::linux` may name
//! these items. Struct sizes are pinned against the C headers in the tests.
#![allow(
    non_snake_case,
    non_camel_case_types,
    dead_code,
    clippy::upper_case_acronyms
)]

use std::ffi::{c_char, c_void};

pub type Bool32 = u32;
pub type DeviceSize = u64;
pub type Flags = u32;
pub type Result = i32;

// Dispatchable handles are pointers; the rest are 64-bit integers.
pub type Instance = *mut c_void;
pub type PhysicalDevice = *mut c_void;
pub type Device = *mut c_void;
pub type Queue = *mut c_void;
pub type CommandBuffer = *mut c_void;
pub type Image = u64;
pub type ImageView = u64;
pub type Buffer = u64;
pub type DeviceMemory = u64;
pub type Sampler = u64;
pub type DescriptorSetLayout = u64;
pub type PipelineLayout = u64;
pub type Pipeline = u64;
pub type ShaderModule = u64;
pub type CommandPool = u64;
pub type Fence = u64;
pub type Semaphore = u64;

pub const SUCCESS: Result = 0;
pub const TIMEOUT: Result = 2;
pub const INCOMPLETE: Result = 5;
pub const API_VERSION_1_3: u32 = (1 << 22) | (3 << 12);

pub const ST_APPLICATION_INFO: u32 = 0;
pub const ST_INSTANCE_CREATE_INFO: u32 = 1;
pub const ST_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
pub const ST_DEVICE_CREATE_INFO: u32 = 3;
pub const ST_SUBMIT_INFO: u32 = 4;
pub const ST_MEMORY_ALLOCATE_INFO: u32 = 5;
pub const ST_FENCE_CREATE_INFO: u32 = 8;
pub const ST_SEMAPHORE_CREATE_INFO: u32 = 9;
pub const ST_BUFFER_CREATE_INFO: u32 = 12;
pub const ST_IMAGE_CREATE_INFO: u32 = 14;
pub const ST_IMAGE_VIEW_CREATE_INFO: u32 = 15;
pub const ST_SHADER_MODULE_CREATE_INFO: u32 = 16;
pub const ST_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
pub const ST_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO: u32 = 19;
pub const ST_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO: u32 = 20;
pub const ST_PIPELINE_VIEWPORT_STATE_CREATE_INFO: u32 = 22;
pub const ST_PIPELINE_RASTERIZATION_STATE_CREATE_INFO: u32 = 23;
pub const ST_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO: u32 = 24;
pub const ST_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO: u32 = 26;
pub const ST_PIPELINE_DYNAMIC_STATE_CREATE_INFO: u32 = 27;
pub const ST_GRAPHICS_PIPELINE_CREATE_INFO: u32 = 28;
pub const ST_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
pub const ST_SAMPLER_CREATE_INFO: u32 = 31;
pub const ST_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
pub const ST_WRITE_DESCRIPTOR_SET: u32 = 35;
pub const ST_COMMAND_POOL_CREATE_INFO: u32 = 39;
pub const ST_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
pub const ST_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
pub const ST_IMAGE_MEMORY_BARRIER: u32 = 45;
pub const ST_MEMORY_DEDICATED_ALLOCATE_INFO: u32 = 1_000_127_001;
pub const ST_PHYSICAL_DEVICE_PROPERTIES_2: u32 = 1_000_059_001;
pub const ST_FORMAT_PROPERTIES_2: u32 = 1_000_059_002;
pub const ST_IMAGE_FORMAT_PROPERTIES_2: u32 = 1_000_059_003;
pub const ST_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2: u32 = 1_000_059_004;
pub const ST_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO: u32 = 1_000_071_000;
pub const ST_EXTERNAL_IMAGE_FORMAT_PROPERTIES: u32 = 1_000_071_001;
pub const ST_EXTERNAL_MEMORY_IMAGE_CREATE_INFO: u32 = 1_000_072_001;
pub const ST_EXPORT_MEMORY_ALLOCATE_INFO: u32 = 1_000_072_002;
pub const ST_IMPORT_MEMORY_FD_INFO_KHR: u32 = 1_000_074_000;
pub const ST_MEMORY_FD_PROPERTIES_KHR: u32 = 1_000_074_001;
pub const ST_MEMORY_GET_FD_INFO_KHR: u32 = 1_000_074_002;
pub const ST_EXPORT_SEMAPHORE_CREATE_INFO: u32 = 1_000_077_000;
pub const ST_IMPORT_SEMAPHORE_FD_INFO_KHR: u32 = 1_000_079_000;
pub const ST_SEMAPHORE_GET_FD_INFO_KHR: u32 = 1_000_079_001;
pub const SEMAPHORE_IMPORT_TEMPORARY: u32 = 0x1;
pub const ST_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT: u32 = 1_000_158_000;
pub const ST_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT: u32 = 1_000_158_002;
pub const ST_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT: u32 = 1_000_158_003;
pub const ST_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT: u32 = 1_000_158_004;
pub const ST_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT: u32 = 1_000_158_005;
pub const ST_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT: u32 = 1_000_353_000;
pub const ST_RENDERING_INFO: u32 = 1_000_044_000;
pub const ST_RENDERING_ATTACHMENT_INFO: u32 = 1_000_044_001;
pub const ST_PIPELINE_RENDERING_CREATE_INFO: u32 = 1_000_044_002;
pub const ST_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES: u32 = 1_000_044_003;
pub const ST_PHYSICAL_DEVICE_SHADER_DEMOTE_TO_HELPER_INVOCATION_FEATURES: u32 = 1_000_276_000;

pub const FORMAT_R8G8B8A8_UNORM: u32 = 37;
pub const FORMAT_B8G8R8A8_UNORM: u32 = 44;
pub const FORMAT_A2R10G10B10_UNORM_PACK32: u32 = 58;
pub const FORMAT_A2B10G10R10_UNORM_PACK32: u32 = 64;
pub const FORMAT_R16G16B16A16_SFLOAT: u32 = 97;
pub const IMAGE_TYPE_2D: u32 = 1;
pub const IMAGE_VIEW_TYPE_2D: u32 = 1;
pub const TILING_OPTIMAL: u32 = 0;
pub const TILING_LINEAR: u32 = 1;
pub const TILING_DRM_FORMAT_MODIFIER_EXT: u32 = 1_000_158_000;
pub const USAGE_TRANSFER_SRC: u32 = 0x1;
pub const USAGE_TRANSFER_DST: u32 = 0x2;
pub const USAGE_SAMPLED: u32 = 0x4;
pub const USAGE_COLOR_ATTACHMENT: u32 = 0x10;
pub const LAYOUT_UNDEFINED: u32 = 0;
pub const LAYOUT_GENERAL: u32 = 1;
pub const LAYOUT_COLOR_ATTACHMENT: u32 = 2;
pub const LAYOUT_SHADER_READ_ONLY: u32 = 5;
pub const LAYOUT_TRANSFER_SRC: u32 = 6;
pub const LAYOUT_TRANSFER_DST: u32 = 7;
pub const MEMORY_DEVICE_LOCAL: u32 = 0x1;
pub const MEMORY_HOST_VISIBLE: u32 = 0x2;
pub const MEMORY_HOST_COHERENT: u32 = 0x4;
pub const QUEUE_GRAPHICS: u32 = 0x1;
pub const QUEUE_FAMILY_IGNORED: u32 = !0;
pub const QUEUE_FAMILY_FOREIGN_EXT: u32 = !2;
pub const HANDLE_TYPE_DMA_BUF: u32 = 0x200;
pub const SEMAPHORE_HANDLE_SYNC_FD: u32 = 0x10;
pub const ASPECT_COLOR: u32 = 0x1;
pub const ASPECT_MEMORY_PLANE_0: u32 = 0x80;
pub const ASPECT_MEMORY_PLANE_1: u32 = 0x100;
pub const ASPECT_MEMORY_PLANE_2: u32 = 0x200;
pub const ASPECT_MEMORY_PLANE_3: u32 = 0x400;
pub const STAGE_TOP_OF_PIPE: u32 = 0x1;
pub const STAGE_FRAGMENT_SHADER: u32 = 0x80;
pub const STAGE_COLOR_ATTACHMENT_OUTPUT: u32 = 0x400;
pub const STAGE_TRANSFER: u32 = 0x1000;
pub const STAGE_BOTTOM_OF_PIPE: u32 = 0x2000;
pub const STAGE_ALL_COMMANDS: u32 = 0x10000;
pub const ACCESS_SHADER_READ: u32 = 0x20;
pub const ACCESS_COLOR_ATTACHMENT_READ: u32 = 0x80;
pub const ACCESS_COLOR_ATTACHMENT_WRITE: u32 = 0x100;
pub const ACCESS_TRANSFER_READ: u32 = 0x800;
pub const ACCESS_TRANSFER_WRITE: u32 = 0x1000;
pub const ACCESS_MEMORY_READ: u32 = 0x8000;
pub const ACCESS_MEMORY_WRITE: u32 = 0x10000;
pub const TOPOLOGY_TRIANGLE_STRIP: u32 = 4;
pub const BLEND_ZERO: u32 = 0;
pub const BLEND_ONE: u32 = 1;
pub const BLEND_ONE_MINUS_SRC_ALPHA: u32 = 7;
pub const COLOR_RGBA: u32 = 0xf;
pub const DYNAMIC_VIEWPORT: u32 = 0;
pub const DYNAMIC_SCISSOR: u32 = 1;
pub const SHADER_STAGE_VERTEX: u32 = 0x1;
pub const SHADER_STAGE_FRAGMENT: u32 = 0x10;
pub const DESCRIPTOR_COMBINED_IMAGE_SAMPLER: u32 = 1;
pub const DESCRIPTOR_SET_LAYOUT_PUSH_DESCRIPTOR: u32 = 0x1;
pub const BIND_POINT_GRAPHICS: u32 = 0;
pub const LOAD_OP_LOAD: u32 = 0;
pub const LOAD_OP_CLEAR: u32 = 1;
pub const STORE_OP_STORE: u32 = 0;
pub const FILTER_NEAREST: u32 = 0;
pub const FILTER_LINEAR: u32 = 1;
pub const ADDRESS_CLAMP_TO_EDGE: u32 = 2;
pub const POOL_RESET_COMMAND_BUFFER: u32 = 0x2;
pub const BEGIN_ONE_TIME_SUBMIT: u32 = 0x1;
pub const FENCE_SIGNALED: u32 = 0x1;
pub const BUFFER_TRANSFER_SRC: u32 = 0x1;
pub const BUFFER_TRANSFER_DST: u32 = 0x2;
pub const FEATURE_SAMPLED_IMAGE: u32 = 0x1;
pub const FEATURE_COLOR_ATTACHMENT: u32 = 0x80;
pub const FEATURE_SAMPLED_IMAGE_FILTER_LINEAR: u32 = 0x1000;
pub const EXTERNAL_MEMORY_FEATURE_EXPORTABLE: u32 = 0x2;
pub const EXTERNAL_MEMORY_FEATURE_IMPORTABLE: u32 = 0x4;
pub const DEVICE_TYPE_INTEGRATED: u32 = 1;
pub const DEVICE_TYPE_DISCRETE: u32 = 2;
pub const DEVICE_TYPE_CPU: u32 = 4;

#[repr(C)]
pub struct ApplicationInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub pApplicationName: *const c_char,
    pub applicationVersion: u32,
    pub pEngineName: *const c_char,
    pub engineVersion: u32,
    pub apiVersion: u32,
}

#[repr(C)]
pub struct InstanceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub pApplicationInfo: *const ApplicationInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
}

#[repr(C)]
pub struct PhysicalDeviceProperties {
    pub apiVersion: u32,
    pub driverVersion: u32,
    pub vendorID: u32,
    pub deviceID: u32,
    pub deviceType: u32,
    pub deviceName: [c_char; 256],
    pub pipelineCacheUUID: [u8; 16],
    /// `VkPhysicalDeviceLimits` (504 bytes, 8-byte aligned); unread.
    pub limits: [u64; 63],
    /// `VkPhysicalDeviceSparseProperties` (5 × VkBool32); unread.
    pub sparseProperties: [u32; 5],
}

#[repr(C)]
pub struct PhysicalDeviceProperties2 {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub properties: PhysicalDeviceProperties,
}

#[repr(C)]
pub struct PhysicalDeviceDrmPropertiesEXT {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub hasPrimary: Bool32,
    pub hasRender: Bool32,
    pub primaryMajor: i64,
    pub primaryMinor: i64,
    pub renderMajor: i64,
    pub renderMinor: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Extent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct QueueFamilyProperties {
    pub queueFlags: Flags,
    pub queueCount: u32,
    pub timestampValidBits: u32,
    pub minImageTransferGranularity: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryType {
    pub propertyFlags: Flags,
    pub heapIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryHeap {
    pub size: DeviceSize,
    pub flags: Flags,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PhysicalDeviceMemoryProperties {
    pub memoryTypeCount: u32,
    pub memoryTypes: [MemoryType; 32],
    pub memoryHeapCount: u32,
    pub memoryHeaps: [MemoryHeap; 16],
}

#[repr(C)]
pub struct ExtensionProperties {
    pub extensionName: [c_char; 256],
    pub specVersion: u32,
}

#[repr(C)]
pub struct DeviceQueueCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub queueFamilyIndex: u32,
    pub queueCount: u32,
    pub pQueuePriorities: *const f32,
}

#[repr(C)]
pub struct DeviceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub queueCreateInfoCount: u32,
    pub pQueueCreateInfos: *const DeviceQueueCreateInfo,
    pub enabledLayerCount: u32,
    pub ppEnabledLayerNames: *const *const c_char,
    pub enabledExtensionCount: u32,
    pub ppEnabledExtensionNames: *const *const c_char,
    pub pEnabledFeatures: *const c_void,
}

#[repr(C)]
pub struct PhysicalDeviceDynamicRenderingFeatures {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub dynamicRendering: Bool32,
}

/// Lets fragment shaders `discard` (SPIR-V `OpDemoteToHelperInvocation`);
/// every Vulkan 1.3 device supports it.
#[repr(C)]
pub struct PhysicalDeviceShaderDemoteToHelperInvocationFeatures {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub shaderDemoteToHelperInvocation: Bool32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FormatProperties {
    pub linearTilingFeatures: Flags,
    pub optimalTilingFeatures: Flags,
    pub bufferFeatures: Flags,
}

#[repr(C)]
pub struct FormatProperties2 {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub formatProperties: FormatProperties,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DrmFormatModifierPropertiesEXT {
    pub drmFormatModifier: u64,
    pub drmFormatModifierPlaneCount: u32,
    pub drmFormatModifierTilingFeatures: Flags,
}

#[repr(C)]
pub struct DrmFormatModifierPropertiesListEXT {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub drmFormatModifierCount: u32,
    pub pDrmFormatModifierProperties: *mut DrmFormatModifierPropertiesEXT,
}

#[repr(C)]
pub struct PhysicalDeviceImageFormatInfo2 {
    pub sType: u32,
    pub pNext: *const c_void,
    pub format: u32,
    pub imageType: u32,
    pub tiling: u32,
    pub usage: Flags,
    pub flags: Flags,
}

#[repr(C)]
pub struct PhysicalDeviceExternalImageFormatInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub handleType: u32,
}

#[repr(C)]
pub struct PhysicalDeviceImageDrmFormatModifierInfoEXT {
    pub sType: u32,
    pub pNext: *const c_void,
    pub drmFormatModifier: u64,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ImageFormatProperties {
    pub maxExtent: Extent3D,
    pub maxMipLevels: u32,
    pub maxArrayLayers: u32,
    pub sampleCounts: Flags,
    pub maxResourceSize: DeviceSize,
}

#[repr(C)]
pub struct ImageFormatProperties2 {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub imageFormatProperties: ImageFormatProperties,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ExternalMemoryProperties {
    pub externalMemoryFeatures: Flags,
    pub exportFromImportedHandleTypes: Flags,
    pub compatibleHandleTypes: Flags,
}

#[repr(C)]
pub struct ExternalImageFormatProperties {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub externalMemoryProperties: ExternalMemoryProperties,
}

#[repr(C)]
pub struct ImageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub imageType: u32,
    pub format: u32,
    pub extent: Extent3D,
    pub mipLevels: u32,
    pub arrayLayers: u32,
    pub samples: u32,
    pub tiling: u32,
    pub usage: Flags,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
    pub initialLayout: u32,
}

#[repr(C)]
pub struct ExternalMemoryImageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub handleTypes: Flags,
}

#[repr(C)]
pub struct ImageDrmFormatModifierListCreateInfoEXT {
    pub sType: u32,
    pub pNext: *const c_void,
    pub drmFormatModifierCount: u32,
    pub pDrmFormatModifiers: *const u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SubresourceLayout {
    pub offset: DeviceSize,
    pub size: DeviceSize,
    pub rowPitch: DeviceSize,
    pub arrayPitch: DeviceSize,
    pub depthPitch: DeviceSize,
}

#[repr(C)]
pub struct ImageDrmFormatModifierExplicitCreateInfoEXT {
    pub sType: u32,
    pub pNext: *const c_void,
    pub drmFormatModifier: u64,
    pub drmFormatModifierPlaneCount: u32,
    pub pPlaneLayouts: *const SubresourceLayout,
}

#[repr(C)]
pub struct ImageDrmFormatModifierPropertiesEXT {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub drmFormatModifier: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ImageSubresource {
    pub aspectMask: Flags,
    pub mipLevel: u32,
    pub arrayLayer: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ComponentMapping {
    pub r: u32,
    pub g: u32,
    pub b: u32,
    pub a: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ImageSubresourceRange {
    pub aspectMask: Flags,
    pub baseMipLevel: u32,
    pub levelCount: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
pub struct ImageViewCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub image: Image,
    pub viewType: u32,
    pub format: u32,
    pub components: ComponentMapping,
    pub subresourceRange: ImageSubresourceRange,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MemoryRequirements {
    pub size: DeviceSize,
    pub alignment: DeviceSize,
    pub memoryTypeBits: u32,
}

#[repr(C)]
pub struct MemoryAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub allocationSize: DeviceSize,
    pub memoryTypeIndex: u32,
}

#[repr(C)]
pub struct MemoryDedicatedAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub image: Image,
    pub buffer: Buffer,
}

#[repr(C)]
pub struct ExportMemoryAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub handleTypes: Flags,
}

#[repr(C)]
pub struct ImportMemoryFdInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub handleType: u32,
    pub fd: i32,
}

#[repr(C)]
pub struct MemoryFdPropertiesKHR {
    pub sType: u32,
    pub pNext: *mut c_void,
    pub memoryTypeBits: u32,
}

#[repr(C)]
pub struct MemoryGetFdInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub memory: DeviceMemory,
    pub handleType: u32,
}

#[repr(C)]
pub struct BufferCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub size: DeviceSize,
    pub usage: Flags,
    pub sharingMode: u32,
    pub queueFamilyIndexCount: u32,
    pub pQueueFamilyIndices: *const u32,
}

#[repr(C)]
pub struct SamplerCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub magFilter: u32,
    pub minFilter: u32,
    pub mipmapMode: u32,
    pub addressModeU: u32,
    pub addressModeV: u32,
    pub addressModeW: u32,
    pub mipLodBias: f32,
    pub anisotropyEnable: Bool32,
    pub maxAnisotropy: f32,
    pub compareEnable: Bool32,
    pub compareOp: u32,
    pub minLod: f32,
    pub maxLod: f32,
    pub borderColor: u32,
    pub unnormalizedCoordinates: Bool32,
}

#[repr(C)]
pub struct DescriptorSetLayoutBinding {
    pub binding: u32,
    pub descriptorType: u32,
    pub descriptorCount: u32,
    pub stageFlags: Flags,
    pub pImmutableSamplers: *const Sampler,
}

#[repr(C)]
pub struct DescriptorSetLayoutCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub bindingCount: u32,
    pub pBindings: *const DescriptorSetLayoutBinding,
}

#[repr(C)]
pub struct PushConstantRange {
    pub stageFlags: Flags,
    pub offset: u32,
    pub size: u32,
}

#[repr(C)]
pub struct PipelineLayoutCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub setLayoutCount: u32,
    pub pSetLayouts: *const DescriptorSetLayout,
    pub pushConstantRangeCount: u32,
    pub pPushConstantRanges: *const PushConstantRange,
}

#[repr(C)]
pub struct ShaderModuleCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub codeSize: usize,
    pub pCode: *const u32,
}

#[repr(C)]
pub struct PipelineShaderStageCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub stage: u32,
    pub module: ShaderModule,
    pub pName: *const c_char,
    pub pSpecializationInfo: *const c_void,
}

#[repr(C)]
pub struct PipelineVertexInputStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub vertexBindingDescriptionCount: u32,
    pub pVertexBindingDescriptions: *const c_void,
    pub vertexAttributeDescriptionCount: u32,
    pub pVertexAttributeDescriptions: *const c_void,
}

#[repr(C)]
pub struct PipelineInputAssemblyStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub topology: u32,
    pub primitiveRestartEnable: Bool32,
}

#[repr(C)]
pub struct PipelineViewportStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub viewportCount: u32,
    pub pViewports: *const Viewport,
    pub scissorCount: u32,
    pub pScissors: *const Rect2D,
}

#[repr(C)]
pub struct PipelineRasterizationStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub depthClampEnable: Bool32,
    pub rasterizerDiscardEnable: Bool32,
    pub polygonMode: u32,
    pub cullMode: Flags,
    pub frontFace: u32,
    pub depthBiasEnable: Bool32,
    pub depthBiasConstantFactor: f32,
    pub depthBiasClamp: f32,
    pub depthBiasSlopeFactor: f32,
    pub lineWidth: f32,
}

#[repr(C)]
pub struct PipelineMultisampleStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub rasterizationSamples: u32,
    pub sampleShadingEnable: Bool32,
    pub minSampleShading: f32,
    pub pSampleMask: *const u32,
    pub alphaToCoverageEnable: Bool32,
    pub alphaToOneEnable: Bool32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PipelineColorBlendAttachmentState {
    pub blendEnable: Bool32,
    pub srcColorBlendFactor: u32,
    pub dstColorBlendFactor: u32,
    pub colorBlendOp: u32,
    pub srcAlphaBlendFactor: u32,
    pub dstAlphaBlendFactor: u32,
    pub alphaBlendOp: u32,
    pub colorWriteMask: Flags,
}

#[repr(C)]
pub struct PipelineColorBlendStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub logicOpEnable: Bool32,
    pub logicOp: u32,
    pub attachmentCount: u32,
    pub pAttachments: *const PipelineColorBlendAttachmentState,
    pub blendConstants: [f32; 4],
}

#[repr(C)]
pub struct PipelineDynamicStateCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub dynamicStateCount: u32,
    pub pDynamicStates: *const u32,
}

#[repr(C)]
pub struct PipelineRenderingCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub viewMask: u32,
    pub colorAttachmentCount: u32,
    pub pColorAttachmentFormats: *const u32,
    pub depthAttachmentFormat: u32,
    pub stencilAttachmentFormat: u32,
}

#[repr(C)]
pub struct GraphicsPipelineCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub stageCount: u32,
    pub pStages: *const PipelineShaderStageCreateInfo,
    pub pVertexInputState: *const PipelineVertexInputStateCreateInfo,
    pub pInputAssemblyState: *const PipelineInputAssemblyStateCreateInfo,
    pub pTessellationState: *const c_void,
    pub pViewportState: *const PipelineViewportStateCreateInfo,
    pub pRasterizationState: *const PipelineRasterizationStateCreateInfo,
    pub pMultisampleState: *const PipelineMultisampleStateCreateInfo,
    pub pDepthStencilState: *const c_void,
    pub pColorBlendState: *const PipelineColorBlendStateCreateInfo,
    pub pDynamicState: *const PipelineDynamicStateCreateInfo,
    pub layout: PipelineLayout,
    pub renderPass: u64,
    pub subpass: u32,
    pub basePipelineHandle: Pipeline,
    pub basePipelineIndex: i32,
}

#[repr(C)]
pub struct CommandPoolCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub queueFamilyIndex: u32,
}

#[repr(C)]
pub struct CommandBufferAllocateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub commandPool: CommandPool,
    pub level: u32,
    pub commandBufferCount: u32,
}

#[repr(C)]
pub struct CommandBufferBeginInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub pInheritanceInfo: *const c_void,
}

#[repr(C)]
pub struct SubmitInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub waitSemaphoreCount: u32,
    pub pWaitSemaphores: *const Semaphore,
    pub pWaitDstStageMask: *const Flags,
    pub commandBufferCount: u32,
    pub pCommandBuffers: *const CommandBuffer,
    pub signalSemaphoreCount: u32,
    pub pSignalSemaphores: *const Semaphore,
}

#[repr(C)]
pub struct FenceCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
}

#[repr(C)]
pub struct SemaphoreCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
}

#[repr(C)]
pub struct ExportSemaphoreCreateInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub handleTypes: Flags,
}

#[repr(C)]
pub struct ImportSemaphoreFdInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub semaphore: Semaphore,
    pub flags: Flags,
    pub handleType: u32,
    pub fd: i32,
}

#[repr(C)]
pub struct SemaphoreGetFdInfoKHR {
    pub sType: u32,
    pub pNext: *const c_void,
    pub semaphore: Semaphore,
    pub handleType: u32,
}

#[repr(C)]
pub struct ImageMemoryBarrier {
    pub sType: u32,
    pub pNext: *const c_void,
    pub srcAccessMask: Flags,
    pub dstAccessMask: Flags,
    pub oldLayout: u32,
    pub newLayout: u32,
    pub srcQueueFamilyIndex: u32,
    pub dstQueueFamilyIndex: u32,
    pub image: Image,
    pub subresourceRange: ImageSubresourceRange,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ImageSubresourceLayers {
    pub aspectMask: Flags,
    pub mipLevel: u32,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Offset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BufferImageCopy {
    pub bufferOffset: DeviceSize,
    pub bufferRowLength: u32,
    pub bufferImageHeight: u32,
    pub imageSubresource: ImageSubresourceLayers,
    pub imageOffset: Offset3D,
    pub imageExtent: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ImageCopy {
    pub srcSubresource: ImageSubresourceLayers,
    pub srcOffset: Offset3D,
    pub dstSubresource: ImageSubresourceLayers,
    pub dstOffset: Offset3D,
    pub extent: Extent3D,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Offset2D {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Extent2D {
    pub width: u32,
    pub height: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rect2D {
    pub offset: Offset2D,
    pub extent: Extent2D,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub minDepth: f32,
    pub maxDepth: f32,
}

#[repr(C)]
pub struct RenderingAttachmentInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub imageView: ImageView,
    pub imageLayout: u32,
    pub resolveMode: u32,
    pub resolveImageView: ImageView,
    pub resolveImageLayout: u32,
    pub loadOp: u32,
    pub storeOp: u32,
    /// `VkClearValue`: four floats for a color attachment.
    pub clearValue: [f32; 4],
}

/// `VkClearAttachment` for a color attachment.
#[repr(C)]
pub struct ClearAttachment {
    pub aspectMask: u32,
    pub colorAttachment: u32,
    /// `VkClearValue`: four floats for a color attachment.
    pub clearValue: [f32; 4],
}

#[repr(C)]
pub struct ClearRect {
    pub rect: Rect2D,
    pub baseArrayLayer: u32,
    pub layerCount: u32,
}

#[repr(C)]
pub struct RenderingInfo {
    pub sType: u32,
    pub pNext: *const c_void,
    pub flags: Flags,
    pub renderArea: Rect2D,
    pub layerCount: u32,
    pub viewMask: u32,
    pub colorAttachmentCount: u32,
    pub pColorAttachments: *const RenderingAttachmentInfo,
    pub pDepthAttachment: *const c_void,
    pub pStencilAttachment: *const c_void,
}

#[repr(C)]
pub struct DescriptorImageInfo {
    pub sampler: Sampler,
    pub imageView: ImageView,
    pub imageLayout: u32,
}

#[repr(C)]
pub struct WriteDescriptorSet {
    pub sType: u32,
    pub pNext: *const c_void,
    pub dstSet: u64,
    pub dstBinding: u32,
    pub dstArrayElement: u32,
    pub descriptorCount: u32,
    pub descriptorType: u32,
    pub pImageInfo: *const DescriptorImageInfo,
    pub pBufferInfo: *const c_void,
    pub pTexelBufferView: *const c_void,
}

/// Declares a table of Vulkan entry points and a loader that resolves each
/// one by name, failing with the first missing name.
macro_rules! entry_points {
    ($table:ident { $($name:ident: fn($($arg:ty),* $(,)?) $(-> $ret:ty)?;)* }) => {
        pub struct $table {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl $table {
            /// # Safety
            /// `resolve` must return either null or a pointer to the entry
            /// point with the given name and the declared signature.
            pub unsafe fn load(
                mut resolve: impl FnMut(&std::ffi::CStr) -> *mut c_void,
            ) -> std::result::Result<Self, &'static str> {
                Ok(Self {
                    $($name: {
                        let name = concat!(stringify!($name), "\0");
                        let pointer = resolve(
                            std::ffi::CStr::from_bytes_with_nul(name.as_bytes())
                                .expect("entry point names are NUL-terminated"),
                        );
                        if pointer.is_null() {
                            return Err(stringify!($name));
                        }
                        // SAFETY: the caller guarantees the pointer is this
                        // entry point, whose signature is declared above.
                        unsafe {
                            std::mem::transmute::<
                                *mut c_void,
                                unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                            >(pointer)
                        }
                    },)*
                })
            }
        }
    };
}

pub type GetInstanceProcAddr = unsafe extern "C" fn(Instance, *const c_char) -> *mut c_void;

entry_points!(GlobalFns {
    vkCreateInstance: fn(*const InstanceCreateInfo, *const c_void, *mut Instance) -> Result;
});

entry_points!(InstanceFns {
    vkDestroyInstance: fn(Instance, *const c_void);
    vkEnumeratePhysicalDevices: fn(Instance, *mut u32, *mut PhysicalDevice) -> Result;
    vkGetPhysicalDeviceProperties2: fn(PhysicalDevice, *mut PhysicalDeviceProperties2);
    vkGetPhysicalDeviceQueueFamilyProperties: fn(PhysicalDevice, *mut u32, *mut QueueFamilyProperties);
    vkGetPhysicalDeviceMemoryProperties: fn(PhysicalDevice, *mut PhysicalDeviceMemoryProperties);
    vkGetPhysicalDeviceFormatProperties2: fn(PhysicalDevice, u32, *mut FormatProperties2);
    vkGetPhysicalDeviceImageFormatProperties2: fn(
        PhysicalDevice,
        *const PhysicalDeviceImageFormatInfo2,
        *mut ImageFormatProperties2,
    ) -> Result;
    vkEnumerateDeviceExtensionProperties: fn(PhysicalDevice, *const c_char, *mut u32, *mut ExtensionProperties) -> Result;
    vkCreateDevice: fn(PhysicalDevice, *const DeviceCreateInfo, *const c_void, *mut Device) -> Result;
    vkGetDeviceProcAddr: fn(Device, *const c_char) -> *mut c_void;
});

entry_points!(DeviceFns {
    vkDestroyDevice: fn(Device, *const c_void);
    vkGetDeviceQueue: fn(Device, u32, u32, *mut Queue);
    vkDeviceWaitIdle: fn(Device) -> Result;
    vkCreateImage: fn(Device, *const ImageCreateInfo, *const c_void, *mut Image) -> Result;
    vkDestroyImage: fn(Device, Image, *const c_void);
    vkGetImageMemoryRequirements: fn(Device, Image, *mut MemoryRequirements);
    vkGetImageSubresourceLayout: fn(Device, Image, *const ImageSubresource, *mut SubresourceLayout);
    vkGetImageDrmFormatModifierPropertiesEXT: fn(Device, Image, *mut ImageDrmFormatModifierPropertiesEXT) -> Result;
    vkBindImageMemory: fn(Device, Image, DeviceMemory, DeviceSize) -> Result;
    vkCreateImageView: fn(Device, *const ImageViewCreateInfo, *const c_void, *mut ImageView) -> Result;
    vkDestroyImageView: fn(Device, ImageView, *const c_void);
    vkAllocateMemory: fn(Device, *const MemoryAllocateInfo, *const c_void, *mut DeviceMemory) -> Result;
    vkFreeMemory: fn(Device, DeviceMemory, *const c_void);
    vkMapMemory: fn(Device, DeviceMemory, DeviceSize, DeviceSize, Flags, *mut *mut c_void) -> Result;
    vkGetMemoryFdKHR: fn(Device, *const MemoryGetFdInfoKHR, *mut i32) -> Result;
    vkGetMemoryFdPropertiesKHR: fn(Device, u32, i32, *mut MemoryFdPropertiesKHR) -> Result;
    vkCreateBuffer: fn(Device, *const BufferCreateInfo, *const c_void, *mut Buffer) -> Result;
    vkDestroyBuffer: fn(Device, Buffer, *const c_void);
    vkGetBufferMemoryRequirements: fn(Device, Buffer, *mut MemoryRequirements);
    vkBindBufferMemory: fn(Device, Buffer, DeviceMemory, DeviceSize) -> Result;
    vkCreateSampler: fn(Device, *const SamplerCreateInfo, *const c_void, *mut Sampler) -> Result;
    vkDestroySampler: fn(Device, Sampler, *const c_void);
    vkCreateDescriptorSetLayout: fn(Device, *const DescriptorSetLayoutCreateInfo, *const c_void, *mut DescriptorSetLayout) -> Result;
    vkDestroyDescriptorSetLayout: fn(Device, DescriptorSetLayout, *const c_void);
    vkCreatePipelineLayout: fn(Device, *const PipelineLayoutCreateInfo, *const c_void, *mut PipelineLayout) -> Result;
    vkDestroyPipelineLayout: fn(Device, PipelineLayout, *const c_void);
    vkCreateShaderModule: fn(Device, *const ShaderModuleCreateInfo, *const c_void, *mut ShaderModule) -> Result;
    vkDestroyShaderModule: fn(Device, ShaderModule, *const c_void);
    vkCreateGraphicsPipelines: fn(Device, u64, u32, *const GraphicsPipelineCreateInfo, *const c_void, *mut Pipeline) -> Result;
    vkDestroyPipeline: fn(Device, Pipeline, *const c_void);
    vkCreateCommandPool: fn(Device, *const CommandPoolCreateInfo, *const c_void, *mut CommandPool) -> Result;
    vkDestroyCommandPool: fn(Device, CommandPool, *const c_void);
    vkAllocateCommandBuffers: fn(Device, *const CommandBufferAllocateInfo, *mut CommandBuffer) -> Result;
    vkBeginCommandBuffer: fn(CommandBuffer, *const CommandBufferBeginInfo) -> Result;
    vkEndCommandBuffer: fn(CommandBuffer) -> Result;
    vkResetCommandBuffer: fn(CommandBuffer, Flags) -> Result;
    vkQueueSubmit: fn(Queue, u32, *const SubmitInfo, Fence) -> Result;
    vkCreateFence: fn(Device, *const FenceCreateInfo, *const c_void, *mut Fence) -> Result;
    vkDestroyFence: fn(Device, Fence, *const c_void);
    vkWaitForFences: fn(Device, u32, *const Fence, Bool32, u64) -> Result;
    vkResetFences: fn(Device, u32, *const Fence) -> Result;
    vkGetFenceStatus: fn(Device, Fence) -> Result;
    vkCreateSemaphore: fn(Device, *const SemaphoreCreateInfo, *const c_void, *mut Semaphore) -> Result;
    vkDestroySemaphore: fn(Device, Semaphore, *const c_void);
    vkGetSemaphoreFdKHR: fn(Device, *const SemaphoreGetFdInfoKHR, *mut i32) -> Result;
    vkImportSemaphoreFdKHR: fn(Device, *const ImportSemaphoreFdInfoKHR) -> Result;
    vkCmdPipelineBarrier: fn(
        CommandBuffer, Flags, Flags, Flags, u32, *const c_void, u32, *const c_void, u32, *const ImageMemoryBarrier,
    );
    vkCmdCopyImage: fn(CommandBuffer, Image, u32, Image, u32, u32, *const ImageCopy);
    vkCmdCopyBufferToImage: fn(CommandBuffer, Buffer, Image, u32, u32, *const BufferImageCopy);
    vkCmdCopyImageToBuffer: fn(CommandBuffer, Image, u32, Buffer, u32, *const BufferImageCopy);
    vkCmdBeginRendering: fn(CommandBuffer, *const RenderingInfo);
    vkCmdEndRendering: fn(CommandBuffer);
    vkCmdSetViewport: fn(CommandBuffer, u32, u32, *const Viewport);
    vkCmdSetScissor: fn(CommandBuffer, u32, u32, *const Rect2D);
    vkCmdBindPipeline: fn(CommandBuffer, u32, Pipeline);
    vkCmdPushConstants: fn(CommandBuffer, PipelineLayout, Flags, u32, u32, *const c_void);
    vkCmdPushDescriptorSetKHR: fn(CommandBuffer, u32, PipelineLayout, u32, u32, *const WriteDescriptorSet);
    vkCmdDraw: fn(CommandBuffer, u32, u32, u32, u32);
    vkCmdClearAttachments: fn(CommandBuffer, u32, *const ClearAttachment, u32, *const ClearRect);
});

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    /// Sizes from the C headers (`sizeof` on x86_64 Linux); a mismatch here
    /// would corrupt every call that passes the struct.
    #[test]
    fn struct_sizes_match_the_c_abi() {
        assert_eq!(size_of::<ApplicationInfo>(), 48);
        assert_eq!(size_of::<InstanceCreateInfo>(), 64);
        assert_eq!(size_of::<PhysicalDeviceProperties>(), 824);
        assert_eq!(size_of::<PhysicalDeviceProperties2>(), 840);
        assert_eq!(size_of::<PhysicalDeviceDrmPropertiesEXT>(), 56);
        assert_eq!(size_of::<QueueFamilyProperties>(), 24);
        assert_eq!(size_of::<PhysicalDeviceMemoryProperties>(), 520);
        assert_eq!(size_of::<ExtensionProperties>(), 260);
        assert_eq!(size_of::<DeviceQueueCreateInfo>(), 40);
        assert_eq!(size_of::<DeviceCreateInfo>(), 72);
        assert_eq!(size_of::<PhysicalDeviceDynamicRenderingFeatures>(), 24);
        assert_eq!(
            size_of::<PhysicalDeviceShaderDemoteToHelperInvocationFeatures>(),
            24
        );
        assert_eq!(size_of::<FormatProperties2>(), 32);
        assert_eq!(size_of::<DrmFormatModifierPropertiesEXT>(), 16);
        assert_eq!(size_of::<DrmFormatModifierPropertiesListEXT>(), 32);
        assert_eq!(size_of::<PhysicalDeviceImageFormatInfo2>(), 40);
        assert_eq!(size_of::<PhysicalDeviceExternalImageFormatInfo>(), 24);
        assert_eq!(size_of::<PhysicalDeviceImageDrmFormatModifierInfoEXT>(), 40);
        assert_eq!(size_of::<ImageFormatProperties2>(), 48);
        assert_eq!(size_of::<ExternalImageFormatProperties>(), 32);
        assert_eq!(size_of::<ImageCreateInfo>(), 88);
        assert_eq!(size_of::<ExternalMemoryImageCreateInfo>(), 24);
        assert_eq!(size_of::<ImageDrmFormatModifierListCreateInfoEXT>(), 32);
        assert_eq!(size_of::<SubresourceLayout>(), 40);
        assert_eq!(size_of::<ImageDrmFormatModifierExplicitCreateInfoEXT>(), 40);
        assert_eq!(size_of::<ImageDrmFormatModifierPropertiesEXT>(), 24);
        assert_eq!(size_of::<ImageViewCreateInfo>(), 80);
        assert_eq!(size_of::<MemoryRequirements>(), 24);
        assert_eq!(size_of::<MemoryAllocateInfo>(), 32);
        assert_eq!(size_of::<MemoryDedicatedAllocateInfo>(), 32);
        assert_eq!(size_of::<ImportMemoryFdInfoKHR>(), 24);
        assert_eq!(size_of::<MemoryGetFdInfoKHR>(), 32);
        assert_eq!(size_of::<BufferCreateInfo>(), 56);
        assert_eq!(size_of::<SamplerCreateInfo>(), 80);
        assert_eq!(size_of::<DescriptorSetLayoutBinding>(), 24);
        assert_eq!(size_of::<PipelineLayoutCreateInfo>(), 48);
        assert_eq!(size_of::<ShaderModuleCreateInfo>(), 40);
        assert_eq!(size_of::<PipelineShaderStageCreateInfo>(), 48);
        assert_eq!(size_of::<PipelineRasterizationStateCreateInfo>(), 64);
        assert_eq!(size_of::<PipelineMultisampleStateCreateInfo>(), 48);
        assert_eq!(size_of::<PipelineColorBlendStateCreateInfo>(), 56);
        assert_eq!(size_of::<PipelineRenderingCreateInfo>(), 40);
        assert_eq!(size_of::<GraphicsPipelineCreateInfo>(), 144);
        assert_eq!(size_of::<SubmitInfo>(), 72);
        assert_eq!(size_of::<ImageMemoryBarrier>(), 72);
        assert_eq!(size_of::<BufferImageCopy>(), 56);
        assert_eq!(size_of::<ImageCopy>(), 68);
        assert_eq!(size_of::<RenderingAttachmentInfo>(), 72);
        assert_eq!(size_of::<RenderingInfo>(), 72);
        assert_eq!(size_of::<ClearAttachment>(), 24);
        assert_eq!(size_of::<ClearRect>(), 24);
        assert_eq!(size_of::<DescriptorImageInfo>(), 24);
        assert_eq!(size_of::<WriteDescriptorSet>(), 64);
        assert_eq!(size_of::<SemaphoreGetFdInfoKHR>(), 32);
        assert_eq!(size_of::<ImportSemaphoreFdInfoKHR>(), 40);
    }
}
