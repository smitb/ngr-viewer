//! NGR Viewer VR: the huge Roman Space Telescope images on a dome around you, through OpenXR.

mod app;
mod dome;
mod overlay;
mod renderer;
mod sky;
#[cfg(test)]
mod tests;
mod tiles;
mod xr_input;

use anyhow::{Context, Result, anyhow, bail, ensure};
use app::{App, Head};
use ash::vk::{self, Handle};
use glam::{Mat4, Quat, Vec3, Vec4};
use ngr_core::pyramid;
use openxr as xr;
use renderer::{Gpu, Renderer};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use xr_input::Controls;

const VIEW_TYPE: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;
const EYES: u32 = 2;

const USAGE: &str = "\
ngr-viewer-vr: view Roman Space Telescope images in VR

  ngr-viewer-vr [pack.ngt | folder]        view a tile pack, or all packs in a folder
                                           (default: tiles/)
  ngr-viewer-vr --process [raw] [tiles]    convert the TIFFs in raw/ into tile packs in tiles/";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let base = base_dir();
    let path = |i: usize, default: &str| args.get(i).map_or_else(|| base.join(default), PathBuf::from);
    match args.first().map(String::as_str) {
        Some("--process") => process(&path(1, "raw"), &path(2, "tiles")),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(option) if option.starts_with('-') => bail!("unknown option {option}\n\n{USAGE}"),
        _ => {
            let (packs, first) = find_packs(&path(0, "tiles"))?;
            view(App::new(packs, first)?)
        }
    }
}

/// Folder that holds `raw/` and `tiles/`: the working directory, else next to the executable.
fn base_dir() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    match exe {
        Some(dir) if !cwd.join("tiles").is_dir() && dir.join("tiles").is_dir() => dir,
        _ => cwd,
    }
}

/// All packs in the folder, and which one to show first.
fn find_packs(path: &Path) -> Result<(Vec<PathBuf>, usize)> {
    let is_pack = |p: &Path| p.extension().is_some_and(|e| e == "ngt");
    let dir = if path.is_file() { path.parent().unwrap_or(Path::new(".")) } else { path };
    let mut packs: Vec<PathBuf> = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
        .map(|entries| entries.flatten().map(|e| e.path()).filter(|p| is_pack(p)).collect())
        .unwrap_or_default();
    packs.sort();
    if path.is_file() {
        ensure!(is_pack(path), "{} is not a tile pack; convert TIFFs with --process", path.display());
        let first = packs.iter().position(|p| p.file_name() == path.file_name()).unwrap_or(0);
        return Ok((packs, first));
    }
    ensure!(
        !packs.is_empty(),
        "no tile packs (.ngt) in {}\nPut Roman TIFFs in raw/ and run ngr-viewer-vr --process, or copy the \
         tiles/ folder of the desktop viewer.",
        path.display()
    );
    Ok((packs, 0))
}

fn process(raw: &Path, tiles: &Path) -> Result<()> {
    let files = pyramid::tiffs_in(raw)?;
    ensure!(!files.is_empty(), "no TIFF files in {}", raw.display());
    let progress = pyramid::SharedProgress::default();
    // An interrupted conversion leaves only a .part file, which the next run overwrites.
    let cancel = AtomicBool::new(false);
    let start = Instant::now();
    thread::scope(|scope| {
        let worker = scope.spawn(|| pyramid::process_files(&files, tiles, &progress, &cancel));
        let mut last = String::new();
        while !worker.is_finished() {
            thread::sleep(Duration::from_millis(500));
            let p = progress.lock().unwrap().clone();
            let percent = (p.rows_done * 100).checked_div(p.rows_total).unwrap_or(0);
            let line = format!("[{}/{}] {} {percent}%", p.file_idx + 1, p.n_files, p.file);
            if line != last {
                println!("{line}");
                last = line;
            }
        }
    });
    let p = progress.lock().unwrap();
    println!("done in {:.0}s, {} already converted", start.elapsed().as_secs_f32(), p.skipped);
    ensure!(p.errors.is_empty(), "{}", p.errors.join("\n"));
    Ok(())
}

fn view(mut app: App) -> Result<()> {
    let quit = Arc::new(AtomicBool::new(false));
    ctrlc::set_handler({
        let quit = quit.clone();
        move || quit.store(true, Ordering::Relaxed)
    })?;

    let xr_instance = create_xr_instance()?;
    let system = xr_instance
        .system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
        .map_err(|e| anyhow!("no headset available ({e}). Is it connected to WiVRn?"))?;
    println!("Headset: {}", xr_instance.system_properties(system)?.system_name);

    let vk_entry = unsafe { ash::Entry::load()? };
    let gpu = create_gpu(&xr_instance, system, &vk_entry)?;
    let result = run_session(&xr_instance, system, &gpu, &quit, &mut app);
    // On failure the renderer may still hold Vulkan objects; leave those to process exit.
    if result.is_ok() {
        unsafe {
            gpu.device.destroy_device(None);
            gpu.instance.destroy_instance(None);
        }
    }
    result
}

fn create_xr_instance() -> Result<xr::Instance> {
    let entry = unsafe { xr::Entry::load(&()) }
        .map_err(|e| anyhow!("cannot load the OpenXR loader ({e}). On Ubuntu: sudo apt install libopenxr-loader1"))?;
    let no_runtime = |e| {
        anyhow!(
            "no usable OpenXR runtime ({e}). WiVRn only registers itself while a headset is connected, so \
             connect the headset first"
        )
    };
    let available = entry.enumerate_extensions().map_err(no_runtime)?;
    ensure!(available.khr_vulkan_enable2, "the OpenXR runtime does not support XR_KHR_vulkan_enable2");
    let mut extensions = xr::ExtensionSet::default();
    extensions.khr_vulkan_enable2 = true;
    let app = xr::ApplicationInfo {
        application_name: "NGR Viewer VR",
        application_version: 1,
        engine_name: "",
        engine_version: 0,
        api_version: xr::Version::new(1, 0, 0),
    };
    entry.create_instance(&app, &extensions, &[], &()).map_err(no_runtime)
}

/// Creates Vulkan through OpenXR, which picks the GPU and enables the extensions it needs.
fn create_gpu(xr_instance: &xr::Instance, system: xr::SystemId, vk_entry: &ash::Entry) -> Result<Gpu> {
    // The spec requires this call before creating a session.
    let required = xr_instance.graphics_requirements::<xr::Vulkan>(system)?;
    ensure!(
        required.min_api_version_supported <= xr::Version::new(1, 1, 0),
        "the OpenXR runtime needs Vulkan {}, but this app uses 1.1",
        required.min_api_version_supported
    );
    unsafe {
        // The same function pointer, as declared by the ash and openxr crates respectively.
        let get_instance_proc_addr = std::mem::transmute::<
            vk::PFN_vkGetInstanceProcAddr,
            xr::sys::platform::VkGetInstanceProcAddr,
        >(vk_entry.static_fn().get_instance_proc_addr);

        let app = vk::ApplicationInfo::default().application_name(c"NGR Viewer VR").api_version(vk::API_VERSION_1_1);
        let instance_info = vk::InstanceCreateInfo::default().application_info(&app);
        let instance = xr_instance
            .create_vulkan_instance(system, get_instance_proc_addr, (&raw const instance_info).cast())?
            .map_err(vk::Result::from_raw)?;
        let instance = ash::Instance::load(vk_entry.static_fn(), vk::Instance::from_raw(instance as u64));

        let physical_device = xr_instance.vulkan_graphics_device(system, instance.handle().as_raw() as _)?;
        let physical_device = vk::PhysicalDevice::from_raw(physical_device as u64);
        let properties = instance.get_physical_device_properties(physical_device);
        println!("GPU: {}", properties.device_name_as_c_str()?.to_string_lossy());
        ensure!(
            properties.limits.max_image_array_layers >= renderer::TILE_LAYERS,
            "this GPU cannot hold enough image tiles"
        );

        let queue_family = instance
            .get_physical_device_queue_family_properties(physical_device)
            .iter()
            .position(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .context("the GPU has no graphics queue")? as u32;
        let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&[1.0])];
        let device_info = vk::DeviceCreateInfo::default().queue_create_infos(&queues);
        let device = xr_instance
            .create_vulkan_device(
                system,
                get_instance_proc_addr,
                physical_device.as_raw() as _,
                (&raw const device_info).cast(),
            )?
            .map_err(vk::Result::from_raw)?;
        let device = ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(device as u64));
        let queue = device.get_device_queue(queue_family, 0);
        Ok(Gpu { instance, physical_device, device, queue_family, queue })
    }
}

fn run_session(
    xr_instance: &xr::Instance,
    system: xr::SystemId,
    gpu: &Gpu,
    quit: &AtomicBool,
    app: &mut App,
) -> Result<()> {
    let blend_mode = xr_instance.enumerate_environment_blend_modes(system, VIEW_TYPE)?[0];
    let (session, mut frame_waiter, mut frame_stream) = unsafe {
        xr_instance.create_session::<xr::Vulkan>(
            system,
            &xr::vulkan::SessionCreateInfo {
                instance: gpu.instance.handle().as_raw() as _,
                physical_device: gpu.physical_device.as_raw() as _,
                device: gpu.device.handle().as_raw() as _,
                queue_family_index: gpu.queue_family,
                queue_index: 0,
            },
        )?
    };
    let space = session.create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY)?;
    let mut controls = Controls::new(xr_instance, &session)?;

    // One swapchain, with an array layer for each eye.
    let supported = session.enumerate_swapchain_formats()?;
    let format = [vk::Format::R8G8B8A8_SRGB, vk::Format::B8G8R8A8_SRGB]
        .into_iter()
        .find(|format| supported.contains(&(format.as_raw() as u32)))
        .context("the OpenXR runtime offers no 8-bit sRGB swapchain format")?;
    let eye_config = xr_instance.enumerate_view_configuration_views(system, VIEW_TYPE)?[0];
    let extent = vk::Extent2D {
        width: eye_config.recommended_image_rect_width,
        height: eye_config.recommended_image_rect_height,
    };
    let mut swapchain = session.create_swapchain(&xr::SwapchainCreateInfo {
        create_flags: xr::SwapchainCreateFlags::EMPTY,
        usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
        format: format.as_raw() as u32,
        sample_count: 1,
        width: extent.width,
        height: extent.height,
        face_count: 1,
        array_size: EYES,
        mip_count: 1,
    })?;
    let images: Vec<_> = swapchain.enumerate_images()?.into_iter().map(vk::Image::from_raw).collect();
    let mut renderer = Renderer::new(gpu.clone(), format, extent, &images, EYES, app.atlas())?;

    let mut events = xr::EventDataBuffer::new();
    let mut running = false;
    let mut exit_requested = false;
    let mut last_time = None;
    // Dome space to LOCAL space. Set in the first frame, and when the user asks for it.
    let mut dome: Option<Mat4> = None;
    let mut stats = Stats::new();

    'main: loop {
        if quit.load(Ordering::Relaxed) && !exit_requested {
            exit_requested = true;
            // The runtime answers by walking the session through STOPPING to EXITING.
            match session.request_exit() {
                Err(xr::sys::Result::ERROR_SESSION_NOT_RUNNING) => break,
                result => result?,
            }
        }

        while let Some(event) = xr_instance.poll_event(&mut events)? {
            match event {
                xr::Event::SessionStateChanged(change) => match change.state() {
                    xr::SessionState::READY => {
                        session.begin(VIEW_TYPE)?;
                        running = true;
                    }
                    xr::SessionState::STOPPING => {
                        session.end()?;
                        running = false;
                    }
                    xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => break 'main,
                    _ => {}
                },
                xr::Event::InstanceLossPending(_) => break 'main,
                _ => {}
            }
        }
        if !running {
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        // Blocks until it is time to start the next frame.
        let frame = frame_waiter.wait()?;
        let time = frame.predicted_display_time;
        frame_stream.begin()?;
        if !frame.should_render {
            frame_stream.end(time, blend_mode, &[])?;
            continue;
        }
        let dt = last_time.map_or(0.0, |last: xr::Time| (time.as_nanos() - last.as_nanos()) as f32 / 1e9);
        last_time = Some(time);

        let (flags, views) = session.locate_views(VIEW_TYPE, time, &space)?;
        if !flags.contains(xr::ViewStateFlags::ORIENTATION_VALID | xr::ViewStateFlags::POSITION_VALID) {
            frame_stream.end(time, blend_mode, &[])?;
            continue;
        }
        let eyes: Vec<Mat4> = views.iter().map(|v| pose_matrix(v.pose)).collect();

        let started = Instant::now();
        let mut state = controls.read(&session, &space, time)?;
        let to_local = match dome {
            Some(dome) if !state.recenter => dome,
            _ => *dome.insert(centre_dome(&eyes)),
        };
        let to_dome = to_local.inverse();
        for hand in &mut state.input.hands {
            hand.aim = hand.aim.map(|(p, d)| (to_dome.transform_point3(p), to_dome.transform_vector3(d)));
        }
        let head = describe_head(&views, &eyes, to_dome, extent);
        let scene = app.update(&state.input, &head, dt);
        let transforms: Vec<Mat4> =
            views.iter().zip(&eyes).map(|(v, eye)| projection(v.fov) * eye.inverse() * to_local).collect();

        let image_index = swapchain.acquire_image()?;
        swapchain.wait_image(xr::Duration::INFINITE)?;
        renderer.draw(image_index as usize, &scene, &transforms)?;
        swapchain.release_image()?;
        stats.frame(started.elapsed(), scene.tiles.len(), app.missing_tiles());

        let rect = xr::Rect2Di {
            offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di { width: extent.width as i32, height: extent.height as i32 },
        };
        let layer_views: Vec<_> = (0..)
            .zip(&views)
            .map(|(eye, view)| {
                xr::CompositionLayerProjectionView::new().pose(view.pose).fov(view.fov).sub_image(
                    xr::SwapchainSubImage::new().swapchain(&swapchain).image_array_index(eye).image_rect(rect),
                )
            })
            .collect();
        let layer = xr::CompositionLayerProjection::new().space(&space).views(&layer_views);
        frame_stream.end(time, blend_mode, &[&layer])?;
    }

    // Our views of the swapchain images must go before the swapchain itself, which is dropped,
    // along with the session, when this function returns.
    renderer.destroy();
    println!("Bye!");
    Ok(())
}

fn pose_matrix(pose: xr::Posef) -> Mat4 {
    let (p, q) = (pose.position, pose.orientation);
    Mat4::from_rotation_translation(Quat::from_xyzw(q.x, q.y, q.z, q.w), Vec3::new(p.x, p.y, p.z))
}

/// Perspective projection for an off-center field of view. Right-handed, Y up, depth 0 to 1.
fn projection(fov: xr::Fovf) -> Mat4 {
    const NEAR: f32 = 0.05;
    const FAR: f32 = 100.0;
    let (left, right) = (fov.angle_left.tan(), fov.angle_right.tan());
    let (down, up) = (fov.angle_down.tan(), fov.angle_up.tan());
    let (width, height) = (right - left, up - down);
    Mat4::from_cols(
        Vec4::new(2.0 / width, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 2.0 / height, 0.0, 0.0),
        Vec4::new((right + left) / width, (up + down) / height, -FAR / (FAR - NEAR), -1.0),
        Vec4::new(0.0, 0.0, -FAR * NEAR / (FAR - NEAR), 0.0),
    )
}

/// Between the eyes, looking the average way.
fn head_position_and_forward(eyes: &[Mat4]) -> (Vec3, Vec3) {
    let position = eyes.iter().map(|e| e.w_axis.truncate()).sum::<Vec3>() / eyes.len() as f32;
    let forward = eyes.iter().map(|e| -e.z_axis.truncate()).sum::<Vec3>().normalize();
    (position, forward)
}

/// Put the dome's centre at the head and its front where the user looks, keeping it level.
fn centre_dome(eyes: &[Mat4]) -> Mat4 {
    let (position, forward) = head_position_and_forward(eyes);
    let yaw = (-forward.x).atan2(-forward.z);
    let pitch = forward.y.clamp(-1.0, 1.0).asin();
    Mat4::from_rotation_translation(Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch), position)
}

fn describe_head(views: &[xr::View], eyes: &[Mat4], to_dome: Mat4, extent: vk::Extent2D) -> Head {
    let (position, forward) = head_position_and_forward(eyes);
    let mut half_angle = 0.0f32;
    let mut pixels_per_radian = 0.0f32;
    for (view, eye) in views.iter().zip(eyes) {
        let f = view.fov;
        for (x, y) in [
            (f.angle_left, f.angle_up),
            (f.angle_right, f.angle_up),
            (f.angle_left, f.angle_down),
            (f.angle_right, f.angle_down),
        ] {
            let corner = eye.transform_vector3(Vec3::new(x.tan(), y.tan(), -1.0));
            half_angle = half_angle.max(corner.angle_between(forward));
        }
        pixels_per_radian = pixels_per_radian.max(extent.width as f32 / (f.angle_right.tan() - f.angle_left.tan()));
    }
    Head {
        position: to_dome.transform_point3(position),
        forward: to_dome.transform_vector3(forward),
        half_angle,
        pixels_per_radian,
    }
}

/// Prints performance figures every few seconds if NGR_STATS is set.
struct Stats {
    enabled: bool,
    since: Instant,
    frames: u32,
    slowest: Duration,
}

impl Stats {
    fn new() -> Stats {
        Stats {
            enabled: std::env::var_os("NGR_STATS").is_some(),
            since: Instant::now(),
            frames: 0,
            slowest: Duration::ZERO,
        }
    }

    fn frame(&mut self, cpu: Duration, tiles: usize, missing: usize) {
        self.frames += 1;
        self.slowest = self.slowest.max(cpu);
        let elapsed = self.since.elapsed().as_secs_f32();
        if self.enabled && elapsed > 3.0 {
            let fps = self.frames as f32 / elapsed;
            let slowest = self.slowest.as_secs_f32() * 1000.0;
            println!("{fps:.0} fps, slowest frame {slowest:.1} ms, {tiles} tiles drawn, {missing} loading");
            *self = Stats { enabled: true, since: Instant::now(), frames: 0, slowest: Duration::ZERO };
        }
    }
}
