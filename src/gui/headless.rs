use std::fs::{self, File};
use std::future::Future;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

use egui::{Pos2, RawInput, Rect, vec2};
use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor, wgpu};

use crate::config::{SttProvider, ThemeMode, UiLang};
use crate::error::VoxError;
use crate::gui::theme::Palette;
use crate::gui::views::{GuiState, GuiTab, render_hud_ui, render_main_ui};

const WARMUP_PASSES: usize = 3;
const GPU_POLL_TIMEOUT: Duration = Duration::from_secs(10);

struct ShotSpec {
    filename: &'static str,
    width: u32,
    height: u32,
    theme: ThemeMode,
    tab: Option<GuiTab>,
}

const SHOTS: &[ShotSpec] = &[
    ShotSpec {
        filename: "dashboard-dark.png",
        width: 1120,
        height: 720,
        theme: ThemeMode::Dark,
        tab: Some(GuiTab::Dashboard),
    },
    ShotSpec {
        filename: "dashboard-light.png",
        width: 1120,
        height: 720,
        theme: ThemeMode::Light,
        tab: Some(GuiTab::Dashboard),
    },
    ShotSpec {
        filename: "pairing-dark.png",
        width: 1120,
        height: 720,
        theme: ThemeMode::Dark,
        tab: Some(GuiTab::Pairing),
    },
    ShotSpec {
        filename: "history-dark.png",
        width: 1120,
        height: 720,
        theme: ThemeMode::Dark,
        tab: Some(GuiTab::History),
    },
    ShotSpec {
        filename: "settings-dark.png",
        width: 1120,
        height: 720,
        theme: ThemeMode::Dark,
        tab: Some(GuiTab::Settings),
    },
    ShotSpec {
        filename: "hud-dark.png",
        width: 340,
        height: 76,
        theme: ThemeMode::Dark,
        tab: None,
    },
];

pub fn render_screenshots(out_dir: &Path) -> Result<Vec<PathBuf>, VoxError> {
    fs::create_dir_all(out_dir)?;

    let (device, queue) = init_headless_wgpu()?;
    let mut written = Vec::with_capacity(SHOTS.len());

    for shot in SHOTS {
        let mut state = GuiState::demo_fixture(shot.theme);
        let palette = Palette::for_mode(shot.theme);
        let clear = if shot.tab.is_some() {
            palette.bg
        } else {
            palette.card
        };
        if let Some(tab) = shot.tab {
            state.tab = tab;
        }

        let rgba = render_single_frame(&device, &queue, shot.width, shot.height, clear, |ui| {
            if shot.tab.is_some() {
                render_main_ui(ui, &mut state);
            } else {
                render_hud_ui(ui, &mut state);
            }
        })?;

        let out_path = out_dir.join(shot.filename);
        write_png(&out_path, shot.width, shot.height, &rgba)?;
        written.push(out_path);
    }

    Ok(written)
}

pub fn render_tab_screenshot(
    out_path: &Path,
    theme: ThemeMode,
    tab: GuiTab,
    ui_lang: UiLang,
) -> Result<(), VoxError> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let (device, queue) = init_headless_wgpu()?;
    let mut state = GuiState::demo_fixture(theme);
    state.tab = tab;
    state.ui_lang = ui_lang;
    state.config.ui_language = ui_lang;
    let palette = Palette::for_mode(theme);
    let rgba = render_single_frame(&device, &queue, 1120, 720, palette.bg, |ui| {
        render_main_ui(ui, &mut state);
    })?;
    write_png(out_path, 1120, 720, &rgba)
}

pub fn render_parakeet_settings_screenshot(
    out_path: &Path,
    theme: ThemeMode,
    ui_lang: UiLang,
    model: crate::parakeet::ModelStatus,
) -> Result<(), VoxError> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let (device, queue) = init_headless_wgpu()?;
    let mut state = GuiState::demo_fixture(theme);
    state.tab = GuiTab::Settings;
    state.ui_lang = ui_lang;
    state.config.ui_language = ui_lang;
    state.config.provider = SttProvider::Parakeet;
    state.config.model = SttProvider::Parakeet.default_model().to_string();
    state.status.provider = SttProvider::Parakeet;
    state.status.model = model;
    let palette = Palette::for_mode(theme);
    let rgba = render_single_frame(&device, &queue, 1120, 720, palette.bg, |ui| {
        render_main_ui(ui, &mut state);
    })?;
    write_png(out_path, 1120, 720, &rgba)
}

fn init_headless_wgpu() -> Result<(wgpu::Device, wgpu::Queue), VoxError> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::VULKAN | wgpu::Backends::GL;
    let instance = wgpu::Instance::new(desc);

    let adapter = block_on_simple(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
        ..Default::default()
    }))
    .map_err(|err| {
        VoxError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no headless wgpu adapter available: {err}"),
        ))
    })?;

    let (device, queue) = block_on_simple(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("voxlink_headless_device"),
        required_features: wgpu::Features::empty(),
        required_limits:
            wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }))
    .map_err(|err| {
        VoxError::Io(io::Error::other(format!(
            "wgpu request_device failed: {err}"
        )))
    })?;

    Ok((device, queue))
}

fn render_single_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    width: u32,
    height: u32,
    clear_color: egui::Color32,
    mut draw: impl FnMut(&mut egui::Ui),
) -> Result<Vec<u8>, VoxError> {
    let egui_ctx = egui::Context::default();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = Renderer::new(device, format, RendererOptions::default());

    let mut final_shapes = Vec::new();
    let mut final_pixels_per_point = 1.0_f32;
    let mut pending_free = Vec::new();

    for pass in 0..=WARMUP_PASSES {
        let raw_input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(width as f32, height as f32),
            )),
            ..Default::default()
        };

        let mut full_output = egui_ctx.run_ui(raw_input, |ui| draw(ui));

        for (id, deltas) in &full_output.textures_delta.set {
            for delta in deltas {
                renderer.update_texture(device, queue, *id, delta);
            }
        }

        if pass == WARMUP_PASSES {
            final_shapes = full_output.shapes;
            final_pixels_per_point = full_output.pixels_per_point;
            pending_free.extend(full_output.textures_delta.free.drain());
        } else {
            for id in full_output.textures_delta.free.drain() {
                renderer.free_texture(&id);
            }
        }
        full_output.textures_delta.clear();
    }

    let paint_jobs = egui_ctx.tessellate(final_shapes, final_pixels_per_point);
    let screen_descriptor = ScreenDescriptor {
        size_in_pixels: [width, height],
        pixels_per_point: final_pixels_per_point,
    };

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("voxlink_offscreen_target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("voxlink_offscreen_encoder"),
    });

    let user_cmd_bufs =
        renderer.update_buffers(device, queue, &mut encoder, &paint_jobs, &screen_descriptor);

    {
        let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("voxlink_offscreen_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(clear_color.r()) / 255.0,
                        g: f64::from(clear_color.g()) / 255.0,
                        b: f64::from(clear_color.b()) / 255.0,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let mut static_pass = render_pass.forget_lifetime();
        renderer.render(&mut static_pass, &paint_jobs, &screen_descriptor);
    }

    let unpadded_bytes_per_row = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
    let staging_size = u64::from(padded_bytes_per_row) * u64::from(height);

    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("voxlink_offscreen_staging"),
        size: staging_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );

    let mut submissions = user_cmd_bufs;
    submissions.push(encoder.finish());
    queue.submit(submissions);

    let slice = staging.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });

    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(GPU_POLL_TIMEOUT),
        })
        .map_err(|err| VoxError::Io(io::Error::other(format!("wgpu poll failed: {err}"))))?;

    rx.recv_timeout(GPU_POLL_TIMEOUT)
        .map_err(|err| VoxError::Io(io::Error::new(io::ErrorKind::TimedOut, err.to_string())))?
        .map_err(|err| VoxError::Io(io::Error::other(format!("buffer map failed: {err}"))))?;

    let mapped = slice
        .get_mapped_range()
        .map_err(|err| VoxError::Io(io::Error::other(format!("mapped range error: {err}"))))?;
    let mut rgba = Vec::with_capacity((unpadded_bytes_per_row * height) as usize);
    for row in 0..height as usize {
        let start = row * padded_bytes_per_row as usize;
        let end = start + unpadded_bytes_per_row as usize;
        rgba.extend_from_slice(&mapped[start..end]);
    }
    drop(mapped);
    staging.unmap();

    for id in pending_free {
        renderer.free_texture(&id);
    }

    Ok(rgba)
}

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), VoxError> {
    let file = File::create(path)?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|err| VoxError::Io(io::Error::other(format!("PNG header error: {err}"))))?;
    png_writer
        .write_image_data(rgba)
        .map_err(|err| VoxError::Io(io::Error::other(format!("PNG write error: {err}"))))?;
    Ok(())
}

struct ThreadWaker(thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on_simple<F: Future>(fut: F) -> F::Output {
    let mut fut = Box::pin(fut);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        match Pin::as_mut(&mut fut).poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => thread::park_timeout(Duration::from_millis(20)),
        }
    }
}
