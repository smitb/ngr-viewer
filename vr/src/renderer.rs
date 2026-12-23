//! Draws the scene with Vulkan. Knows nothing about OpenXR: it renders into whatever images it is
//! handed.

use crate::overlay::{ATLAS_SIZE, Vertex};
use crate::tiles::UPLOADS_PER_FRAME;
use ash::{prelude::VkResult, vk};
use glam::{Mat4, Vec4};
use ngr_core::pack::TILE;
use std::mem::offset_of;

/// Every Vulkan implementation worth streaming VR from supports 2048 layers; 1024 tiles take 256 MB.
pub const TILE_LAYERS: u32 = 1024;
const TILE_FORMAT: vk::Format = vk::Format::R8G8B8A8_SRGB;
const TILE_BYTES: usize = (TILE * TILE * 4) as usize;
const ATLAS_FORMAT: vk::Format = vk::Format::R8_UNORM;
// Every Vulkan device supports 4x MSAA for color attachments.
const SAMPLES: vk::SampleCountFlags = vk::SampleCountFlags::TYPE_4;
const FRAMES_IN_FLIGHT: usize = 2;
const MAX_VERTICES: usize = 100_000;
const STAGES: vk::ShaderStageFlags =
    vk::ShaderStageFlags::from_raw(vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw());

pub struct TileDraw {
    /// Left, bottom, right, top on the image plane.
    pub plane: Vec4,
    pub uv: Vec4,
    pub layer: u32,
    /// Subdivisions per side.
    pub cells: u32,
}

/// A decoded tile, RGBA, to be copied to a texture layer before drawing.
pub struct Upload {
    pub layer: u32,
    pub pixels: Vec<u8>,
}

pub struct Scene {
    pub tiles: Vec<TileDraw>,
    /// At most `UPLOADS_PER_FRAME`.
    pub uploads: Vec<Upload>,
    pub overlay: Vec<Vertex>,
    pub brightness: f32,
}

/// The Vulkan objects a [`Renderer`] draws with. Owned by the caller, who destroys them after
/// calling [`Renderer::destroy`].
#[derive(Clone)]
pub struct Gpu {
    pub instance: ash::Instance,
    pub physical_device: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue_family: u32,
    pub queue: vk::Queue,
}

/// Matches `Push` in dome.wgsl. The overlay uses only the transform.
#[repr(C)]
struct Push {
    transform: Mat4,
    plane: Vec4,
    uv: Vec4,
    params: Vec4,
}

struct Image {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

/// A host-visible buffer that stays mapped.
struct Buffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    data: *mut u8,
}

struct Target {
    view: vk::ImageView,
    framebuffer: vk::Framebuffer,
}

struct Frame {
    commands: vk::CommandBuffer,
    done: vk::Fence,
    staging: Buffer,
    vertices: Buffer,
}

pub struct Renderer {
    gpu: Gpu,
    extent: vk::Extent2D,
    render_pass: vk::RenderPass,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    dome_pipeline: vk::Pipeline,
    overlay_pipeline: vk::Pipeline,
    sampler: vk::Sampler,
    descriptor_pool: vk::DescriptorPool,
    tiles: Image,
    atlas: Image,
    tiles_set: vk::DescriptorSet,
    atlas_set: vk::DescriptorSet,
    color: Image,
    /// Indexed by image, then by layer (eye).
    targets: Vec<Vec<Target>>,
    command_pool: vk::CommandPool,
    frames: Vec<Frame>,
    next_frame: usize,
}

impl Renderer {
    /// `images` are 2D array images with `layers` layers each. `atlas` is the font atlas.
    pub fn new(
        gpu: Gpu,
        format: vk::Format,
        extent: vk::Extent2D,
        images: &[vk::Image],
        layers: u32,
        atlas: &[u8],
    ) -> VkResult<Self> {
        assert_eq!(atlas.len(), ATLAS_SIZE * ATLAS_SIZE);
        let device = &gpu.device;
        let render_pass = create_render_pass(device, format)?;

        let binding = |binding, kind| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        };
        let bindings = [binding(0, vk::DescriptorType::SAMPLED_IMAGE), binding(1, vk::DescriptorType::SAMPLER)];
        let set_layout = unsafe {
            device
                .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)?
        };
        let set_layouts = [set_layout; 2];
        let push_constants = [vk::PushConstantRange { stage_flags: STAGES, offset: 0, size: size_of::<Push>() as u32 }];
        let pipeline_layout = unsafe {
            device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&set_layouts[..1])
                    .push_constant_ranges(&push_constants),
                None,
            )?
        };
        let dome = include_bytes!(concat!(env!("OUT_DIR"), "/dome.spv"));
        let overlay = include_bytes!(concat!(env!("OUT_DIR"), "/overlay.spv"));
        let dome_pipeline = create_pipeline(device, render_pass, pipeline_layout, dome, false)?;
        let overlay_pipeline = create_pipeline(device, render_pass, pipeline_layout, overlay, true)?;

        let sampler = unsafe {
            device.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?
        };
        let texture_usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
        let single = vk::SampleCountFlags::TYPE_1;
        let tile_extent = vk::Extent2D { width: TILE, height: TILE };
        let tiles = create_image(&gpu, TILE_FORMAT, tile_extent, TILE_LAYERS, single, texture_usage)?;
        let atlas_extent = vk::Extent2D { width: ATLAS_SIZE as u32, height: ATLAS_SIZE as u32 };
        let atlas_image = create_image(&gpu, ATLAS_FORMAT, atlas_extent, 1, single, texture_usage)?;
        let color = create_image(&gpu, format, extent, 1, SAMPLES, vk::ImageUsageFlags::COLOR_ATTACHMENT)?;

        let pool_sizes = [vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::SAMPLER]
            .map(|ty| vk::DescriptorPoolSize { ty, descriptor_count: 2 });
        let descriptor_pool = unsafe {
            device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default().max_sets(2).pool_sizes(&pool_sizes),
                None,
            )?
        };
        let sets = unsafe {
            device.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default().descriptor_pool(descriptor_pool).set_layouts(&set_layouts),
            )?
        };
        for (&set, image) in sets.iter().zip([&tiles, &atlas_image]) {
            let images = [vk::DescriptorImageInfo::default()
                .image_view(image.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let samplers = [vk::DescriptorImageInfo::default().sampler(sampler)];
            let write = vk::WriteDescriptorSet::default().dst_set(set);
            let writes = [
                write.dst_binding(0).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&images),
                write.dst_binding(1).descriptor_type(vk::DescriptorType::SAMPLER).image_info(&samplers),
            ];
            unsafe { device.update_descriptor_sets(&writes, &[]) };
        }

        let create_target = |image, layer| {
            let view = create_view(device, image, format, vk::ImageViewType::TYPE_2D, layer, 1)?;
            let framebuffer = unsafe {
                device.create_framebuffer(
                    &vk::FramebufferCreateInfo::default()
                        .render_pass(render_pass)
                        .attachments(&[color.view, view])
                        .width(extent.width)
                        .height(extent.height)
                        .layers(1),
                    None,
                )?
            };
            Ok(Target { view, framebuffer })
        };
        let targets = images
            .iter()
            .map(|&image| (0..layers).map(|layer| create_target(image, layer)).collect())
            .collect::<VkResult<_>>()?;

        let command_pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?
        };
        let command_buffers = unsafe {
            device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(command_pool)
                    .command_buffer_count(FRAMES_IN_FLIGHT as u32),
            )?
        };
        let signaled = vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED);
        let staging_size = UPLOADS_PER_FRAME * TILE_BYTES;
        assert!(staging_size >= atlas.len());
        let frames = command_buffers
            .into_iter()
            .map(|commands| {
                Ok(Frame {
                    commands,
                    done: unsafe { device.create_fence(&signaled, None)? },
                    staging: create_buffer(&gpu, staging_size, vk::BufferUsageFlags::TRANSFER_SRC)?,
                    vertices: create_buffer(
                        &gpu,
                        MAX_VERTICES * size_of::<Vertex>(),
                        vk::BufferUsageFlags::VERTEX_BUFFER,
                    )?,
                })
            })
            .collect::<VkResult<Vec<_>>>()?;

        let renderer = Self {
            extent,
            render_pass,
            set_layout,
            pipeline_layout,
            dome_pipeline,
            overlay_pipeline,
            sampler,
            descriptor_pool,
            tiles,
            atlas: atlas_image,
            tiles_set: sets[0],
            atlas_set: sets[1],
            color,
            targets,
            command_pool,
            frames,
            next_frame: 0,
            gpu,
        };
        renderer.initialize_textures(atlas)?;
        Ok(renderer)
    }

    fn initialize_textures(&self, atlas: &[u8]) -> VkResult<()> {
        let device = &self.gpu.device;
        let Frame { commands, staging, .. } = &self.frames[0];
        unsafe {
            staging.data.copy_from_nonoverlapping(atlas.as_ptr(), atlas.len());
            device.begin_command_buffer(
                *commands,
                &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            let whole = |image, layers| Region { image, layer: 0, layers };
            let regions = [whole(self.atlas.image, 1), whole(self.tiles.image, TILE_LAYERS)];
            begin_copy(device, *commands, &regions);
            let copy = copy_region(0, 0, ATLAS_SIZE as u32);
            device.cmd_copy_buffer_to_image(
                *commands,
                staging.buffer,
                self.atlas.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[copy],
            );
            end_copy(device, *commands, &regions);
            device.end_command_buffer(*commands)?;
            device.queue_submit(
                self.gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&[*commands])],
                vk::Fence::null(),
            )?;
            device.queue_wait_idle(self.gpu.queue)
        }
    }

    /// Submits a draw of the scene to image `image_index`, one layer per dome-to-clip matrix.
    pub fn draw(&mut self, image_index: usize, scene: &Scene, transforms: &[Mat4]) -> VkResult<()> {
        let device = &self.gpu.device;
        let frame = &self.frames[self.next_frame];
        let commands = frame.commands;
        let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: self.extent };
        let viewport = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: self.extent.width as f32,
            height: self.extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        // Whole triangles only, should the overlay ever be too large.
        let vertex_count = scene.overlay.len().min(MAX_VERTICES / 3 * 3);
        let uploads = &scene.uploads[..scene.uploads.len().min(UPLOADS_PER_FRAME)];

        unsafe {
            device.wait_for_fences(&[frame.done], true, u64::MAX)?;
            frame
                .vertices
                .data
                .copy_from_nonoverlapping(scene.overlay.as_ptr().cast(), vertex_count * size_of::<Vertex>());
            device.begin_command_buffer(
                commands,
                &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;

            if !uploads.is_empty() {
                let mut regions = vec![];
                let mut copies = vec![];
                for (i, upload) in uploads.iter().enumerate() {
                    assert_eq!(upload.pixels.len(), TILE_BYTES);
                    let offset = i * TILE_BYTES;
                    frame.staging.data.add(offset).copy_from_nonoverlapping(upload.pixels.as_ptr(), TILE_BYTES);
                    regions.push(Region { image: self.tiles.image, layer: upload.layer, layers: 1 });
                    copies.push(copy_region(offset, upload.layer, TILE));
                }
                begin_copy(device, commands, &regions);
                device.cmd_copy_buffer_to_image(
                    commands,
                    frame.staging.buffer,
                    self.tiles.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &copies,
                );
                end_copy(device, commands, &regions);
            }

            device.cmd_set_viewport(commands, 0, &[viewport]);
            device.cmd_set_scissor(commands, 0, &[area]);
            let clear_values = [vk::ClearValue { color: vk::ClearColorValue { float32: [0.0, 0.0, 0.0, 1.0] } }];
            for (target, &transform) in self.targets[image_index].iter().zip(transforms) {
                device.cmd_begin_render_pass(
                    commands,
                    &vk::RenderPassBeginInfo::default()
                        .render_pass(self.render_pass)
                        .framebuffer(target.framebuffer)
                        .render_area(area)
                        .clear_values(&clear_values),
                    vk::SubpassContents::INLINE,
                );
                self.bind(commands, self.dome_pipeline, self.tiles_set);
                for tile in &scene.tiles {
                    self.push(
                        commands,
                        &Push {
                            transform,
                            plane: tile.plane,
                            uv: tile.uv,
                            params: Vec4::new(
                                tile.layer as f32,
                                scene.brightness,
                                crate::dome::RADIUS,
                                tile.cells as f32,
                            ),
                        },
                    );
                    device.cmd_draw(commands, tile.cells * tile.cells * 6, 1, 0, 0);
                }
                if vertex_count > 0 {
                    self.bind(commands, self.overlay_pipeline, self.atlas_set);
                    self.push(commands, &Push { transform, plane: Vec4::ZERO, uv: Vec4::ZERO, params: Vec4::ZERO });
                    device.cmd_bind_vertex_buffers(commands, 0, &[frame.vertices.buffer], &[0]);
                    device.cmd_draw(commands, vertex_count as u32, 1, 0, 0);
                }
                device.cmd_end_render_pass(commands);
            }

            device.end_command_buffer(commands)?;
            device.reset_fences(&[frame.done])?;
            device.queue_submit(
                self.gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&[commands])],
                frame.done,
            )?;
        }
        self.next_frame = (self.next_frame + 1) % FRAMES_IN_FLIGHT;
        Ok(())
    }

    fn bind(&self, commands: vk::CommandBuffer, pipeline: vk::Pipeline, set: vk::DescriptorSet) {
        let (device, point) = (&self.gpu.device, vk::PipelineBindPoint::GRAPHICS);
        unsafe {
            device.cmd_bind_pipeline(commands, point, pipeline);
            device.cmd_bind_descriptor_sets(commands, point, self.pipeline_layout, 0, &[set], &[]);
        }
    }

    fn push(&self, commands: vk::CommandBuffer, push: &Push) {
        unsafe {
            let bytes = std::slice::from_raw_parts((&raw const *push).cast::<u8>(), size_of::<Push>());
            self.gpu.device.cmd_push_constants(commands, self.pipeline_layout, STAGES, 0, bytes);
        }
    }

    /// Waits for the GPU to finish and frees everything the renderer created.
    pub fn destroy(self) {
        let device = &self.gpu.device;
        unsafe {
            // If the device is lost there is nothing left to wait for, so carry on regardless.
            let _ = device.device_wait_idle();
            for frame in &self.frames {
                device.destroy_fence(frame.done, None);
                for buffer in [&frame.staging, &frame.vertices] {
                    device.destroy_buffer(buffer.buffer, None);
                    device.free_memory(buffer.memory, None);
                }
            }
            device.destroy_command_pool(self.command_pool, None);
            for target in self.targets.iter().flatten() {
                device.destroy_framebuffer(target.framebuffer, None);
                device.destroy_image_view(target.view, None);
            }
            for image in [&self.color, &self.tiles, &self.atlas] {
                device.destroy_image_view(image.view, None);
                device.destroy_image(image.image, None);
                device.free_memory(image.memory, None);
            }
            device.destroy_sampler(self.sampler, None);
            device.destroy_descriptor_pool(self.descriptor_pool, None);
            device.destroy_pipeline(self.dome_pipeline, None);
            device.destroy_pipeline(self.overlay_pipeline, None);
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
            device.destroy_render_pass(self.render_pass, None);
        }
    }
}

/// Layers of a texture that are about to be overwritten completely.
struct Region {
    image: vk::Image,
    layer: u32,
    layers: u32,
}

impl Region {
    fn barrier(&self) -> vk::ImageMemoryBarrier<'static> {
        vk::ImageMemoryBarrier::default()
            .image(self.image)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(color_range(self.layer, self.layers))
    }
}

fn begin_copy(device: &ash::Device, commands: vk::CommandBuffer, regions: &[Region]) {
    let barriers: Vec<_> = regions
        .iter()
        .map(|r| {
            r.barrier()
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        })
        .collect();
    // The previous frame may still be reading the old contents.
    let (from, to) = (vk::PipelineStageFlags::FRAGMENT_SHADER, vk::PipelineStageFlags::TRANSFER);
    unsafe { device.cmd_pipeline_barrier(commands, from, to, vk::DependencyFlags::empty(), &[], &[], &barriers) }
}

fn end_copy(device: &ash::Device, commands: vk::CommandBuffer, regions: &[Region]) {
    let barriers: Vec<_> = regions
        .iter()
        .map(|r| {
            r.barrier()
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
        })
        .collect();
    let (from, to) = (vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::FRAGMENT_SHADER);
    unsafe { device.cmd_pipeline_barrier(commands, from, to, vk::DependencyFlags::empty(), &[], &[], &barriers) }
}

fn copy_region(offset: usize, layer: u32, size: u32) -> vk::BufferImageCopy {
    vk::BufferImageCopy::default()
        .buffer_offset(offset as u64)
        .image_extent(vk::Extent3D { width: size, height: size, depth: 1 })
        .image_subresource(vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: layer,
            layer_count: 1,
        })
}

fn color_range(layer: u32, layers: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: layer,
        layer_count: layers,
    }
}

fn create_render_pass(device: &ash::Device, format: vk::Format) -> VkResult<vk::RenderPass> {
    let layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
    let attachment = vk::AttachmentDescription::default()
        .format(format)
        .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
        .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
        .final_layout(layout);
    let attachments = [
        attachment.samples(SAMPLES).load_op(vk::AttachmentLoadOp::CLEAR).store_op(vk::AttachmentStoreOp::DONT_CARE),
        // The multisampled color is resolved into this one, which is what the headset shows.
        attachment
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE),
    ];
    let color_refs = [vk::AttachmentReference { attachment: 0, layout }];
    let resolve_refs = [vk::AttachmentReference { attachment: 1, layout }];
    let subpasses = [vk::SubpassDescription::default()
        .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
        .color_attachments(&color_refs)
        .resolve_attachments(&resolve_refs)];
    // Both eyes and all frames share the multisampled image, so each pass has to wait for the
    // previous one's writes.
    let stage = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
    let write = vk::AccessFlags::COLOR_ATTACHMENT_WRITE;
    let dependencies = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .dst_subpass(0)
        .src_stage_mask(stage)
        .dst_stage_mask(stage)
        .src_access_mask(write)
        .dst_access_mask(write | vk::AccessFlags::COLOR_ATTACHMENT_READ)];
    let info =
        vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpasses).dependencies(&dependencies);
    unsafe { device.create_render_pass(&info, None) }
}

/// The overlay pipeline reads vertices and blends; the dome pipeline does neither.
fn create_pipeline(
    device: &ash::Device,
    render_pass: vk::RenderPass,
    layout: vk::PipelineLayout,
    spirv: &[u8],
    overlay: bool,
) -> VkResult<vk::Pipeline> {
    let code: Vec<u32> = spirv.as_chunks::<4>().0.iter().map(|word| u32::from_le_bytes(*word)).collect();
    let shader = unsafe { device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)? };
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(shader)
            .name(c"vs_main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(shader)
            .name(c"fs_main"),
    ];
    let bindings = [vk::VertexInputBindingDescription {
        binding: 0,
        stride: size_of::<Vertex>() as u32,
        input_rate: vk::VertexInputRate::VERTEX,
    }];
    let attribute = |location, format, offset: usize| vk::VertexInputAttributeDescription {
        location,
        binding: 0,
        format,
        offset: offset as u32,
    };
    let attributes = [
        attribute(0, vk::Format::R32G32B32_SFLOAT, offset_of!(Vertex, position)),
        attribute(1, vk::Format::R32G32_SFLOAT, offset_of!(Vertex, uv)),
        attribute(2, vk::Format::R32G32B32A32_SFLOAT, offset_of!(Vertex, color)),
    ];
    let mut vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    if overlay {
        vertex_input = vertex_input.vertex_binding_descriptions(&bindings).vertex_attribute_descriptions(&attributes);
    }
    let input_assembly =
        vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(SAMPLES);
    let blend_attachments = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(overlay)
        .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .src_alpha_blend_factor(vk::BlendFactor::ZERO)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE)
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let color_blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
    let dynamic = vk::PipelineDynamicStateCreateInfo::default()
        .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);

    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&color_blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .render_pass(render_pass);
    unsafe {
        let pipelines = device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None);
        device.destroy_shader_module(shader, None);
        pipelines.map(|pipelines| pipelines[0]).map_err(|(_, error)| error)
    }
}

fn create_image(
    gpu: &Gpu,
    format: vk::Format,
    extent: vk::Extent2D,
    layers: u32,
    samples: vk::SampleCountFlags,
    usage: vk::ImageUsageFlags,
) -> VkResult<Image> {
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(extent.into())
        .mip_levels(1)
        .array_layers(layers)
        .samples(samples)
        .usage(usage);
    // The shaders declare their textures as arrays, even the atlas with its single layer.
    let kind = if usage.contains(vk::ImageUsageFlags::SAMPLED) {
        vk::ImageViewType::TYPE_2D_ARRAY
    } else {
        vk::ImageViewType::TYPE_2D
    };
    unsafe {
        let image = gpu.device.create_image(&info, None)?;
        let requirements = gpu.device.get_image_memory_requirements(image);
        let memory = allocate(gpu, requirements, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        gpu.device.bind_image_memory(image, memory, 0)?;
        let view = create_view(&gpu.device, image, format, kind, 0, layers)?;
        Ok(Image { image, memory, view })
    }
}

fn create_view(
    device: &ash::Device,
    image: vk::Image,
    format: vk::Format,
    kind: vk::ImageViewType,
    layer: u32,
    layers: u32,
) -> VkResult<vk::ImageView> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(kind)
        .format(format)
        .subresource_range(color_range(layer, layers));
    unsafe { device.create_image_view(&info, None) }
}

fn create_buffer(gpu: &Gpu, size: usize, usage: vk::BufferUsageFlags) -> VkResult<Buffer> {
    let info = vk::BufferCreateInfo::default().size(size as u64).usage(usage);
    unsafe {
        let buffer = gpu.device.create_buffer(&info, None)?;
        let requirements = gpu.device.get_buffer_memory_requirements(buffer);
        let flags = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let memory = allocate(gpu, requirements, flags)?;
        gpu.device.bind_buffer_memory(buffer, memory, 0)?;
        let data = gpu.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?.cast();
        Ok(Buffer { buffer, memory, data })
    }
}

fn allocate(
    gpu: &Gpu,
    requirements: vk::MemoryRequirements,
    flags: vk::MemoryPropertyFlags,
) -> VkResult<vk::DeviceMemory> {
    let properties = unsafe { gpu.instance.get_physical_device_memory_properties(gpu.physical_device) };
    let index = properties
        .memory_types_as_slice()
        .iter()
        .enumerate()
        .position(|(i, kind)| requirements.memory_type_bits & (1 << i) != 0 && kind.property_flags.contains(flags))
        .ok_or(vk::Result::ERROR_FEATURE_NOT_PRESENT)?;
    let info = vk::MemoryAllocateInfo::default().allocation_size(requirements.size).memory_type_index(index as u32);
    unsafe { gpu.device.allocate_memory(&info, None) }
}

/// Rendering without a headset, for tests.
#[cfg(test)]
pub mod offscreen {
    use super::*;

    pub struct Offscreen {
        gpu: Gpu,
        renderer: Option<Renderer>,
        image: Image,
        readback: Buffer,
        pub size: u32,
    }

    impl Offscreen {
        pub fn new(size: u32, atlas: &[u8]) -> Offscreen {
            let entry = unsafe { ash::Entry::load().unwrap() };
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
            let gpu = unsafe {
                let instance =
                    entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None).unwrap();
                let physical_device = instance.enumerate_physical_devices().unwrap()[0];
                let queue_family = instance
                    .get_physical_device_queue_family_properties(physical_device)
                    .iter()
                    .position(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                    .unwrap() as u32;
                let queues =
                    [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&[1.0])];
                let info = vk::DeviceCreateInfo::default().queue_create_infos(&queues);
                let device = instance.create_device(physical_device, &info, None).unwrap();
                let queue = device.get_device_queue(queue_family, 0);
                Gpu { instance, physical_device, device, queue_family, queue }
            };
            // The entry must outlive the instance; it is needed until the process ends.
            std::mem::forget(entry);
            let extent = vk::Extent2D { width: size, height: size };
            let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
            let image = create_image(&gpu, TILE_FORMAT, extent, 1, vk::SampleCountFlags::TYPE_1, usage).unwrap();
            let readback = create_buffer(&gpu, (size * size * 4) as usize, vk::BufferUsageFlags::TRANSFER_DST).unwrap();
            let renderer = Renderer::new(gpu.clone(), TILE_FORMAT, extent, &[image.image], 1, atlas).unwrap();
            Offscreen { gpu, renderer: Some(renderer), image, readback, size }
        }

        pub fn draw(&mut self, scene: &Scene, transform: Mat4) {
            self.renderer.as_mut().unwrap().draw(0, scene, &[transform]).unwrap();
        }

        /// The last drawn image as RGBA rows from the top.
        pub fn read(&self) -> Vec<[u8; 4]> {
            let device = &self.gpu.device;
            let renderer = self.renderer.as_ref().unwrap();
            unsafe {
                device.device_wait_idle().unwrap();
                // Borrow a command buffer, as nothing is in flight any more.
                let commands = renderer.frames[renderer.next_frame].commands;
                device.begin_command_buffer(commands, &vk::CommandBufferBeginInfo::default()).unwrap();
                let barrier = Region { image: self.image.image, layer: 0, layers: 1 }
                    .barrier()
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
                device.cmd_pipeline_barrier(
                    commands,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                device.cmd_copy_image_to_buffer(
                    commands,
                    self.image.image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    self.readback.buffer,
                    &[copy_region(0, 0, self.size)],
                );
                // Restore the layout, so that the image can be read again.
                let back = barrier
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE);
                device.cmd_pipeline_barrier(
                    commands,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[back],
                );
                device.end_command_buffer(commands).unwrap();
                let submit = vk::SubmitInfo::default();
                device.queue_submit(self.gpu.queue, &[submit.command_buffers(&[commands])], vk::Fence::null()).unwrap();
                device.device_wait_idle().unwrap();
                let count = (self.size * self.size) as usize;
                std::slice::from_raw_parts(self.readback.data.cast::<[u8; 4]>(), count).to_vec()
            }
        }
    }

    impl Drop for Offscreen {
        fn drop(&mut self) {
            self.renderer.take().unwrap().destroy();
            let device = &self.gpu.device;
            unsafe {
                device.destroy_image_view(self.image.view, None);
                device.destroy_image(self.image.image, None);
                device.free_memory(self.image.memory, None);
                device.destroy_buffer(self.readback.buffer, None);
                device.free_memory(self.readback.memory, None);
                device.destroy_device(None);
                self.gpu.instance.destroy_instance(None);
            }
        }
    }
}
