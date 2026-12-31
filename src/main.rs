// Latent, a raw photo developer. Copyright (C) 2026 The Latent authors.
// Free software under the GNU General Public License, version 3.
// It comes without any warranty. See the file LICENSE.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{path::PathBuf, sync::Arc};

use eframe::{egui, egui_wgpu, wgpu};
use latent::app::{App, Early};

/// `latent [FILE] [--screenshot PNG]`
fn main() -> eframe::Result {
    let (mut file, mut screenshot) = (None, None);
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--screenshot" {
            screenshot = args.next().map(PathBuf::from);
        } else {
            file = Some(PathBuf::from(arg));
        }
    }

    // Asking for every graphics system loads all their drivers, about 20 MB more than one.
    let usual = if cfg!(target_os = "macos") { wgpu::Backends::METAL } else { wgpu::Backends::VULKAN };
    let chosen = std::env::var_os("WGPU_BACKEND").is_some();
    // Macs have nothing else, and a program can only make one event loop there.
    if cfg!(target_os = "macos") {
        return run((!chosen).then_some(usual), None, &file, &screenshot);
    }
    // The first time with a graphics card that was asked for before the window. If that one can't show anything
    // in the window, eframe looks for one that can.
    if !chosen {
        let early = Early::start(usual, file.as_deref());
        let is_early = early.is_some();
        if run(Some(usual), early, &file, &screenshot).is_ok()
            || is_early && run(Some(usual), None, &file, &screenshot).is_ok()
        {
            return Ok(());
        }
    }
    run(None, None, &file, &screenshot)
}

fn run(
    backends: Option<wgpu::Backends>,
    early: Option<Early>,
    file: &Option<PathBuf>,
    screenshot: &Option<PathBuf>,
) -> eframe::Result {
    let (file, screenshot) = (file.clone(), screenshot.clone());
    // On a Mac it comes with the program, in more sizes. An empty one leaves that alone.
    let icon = if cfg!(target_os = "macos") {
        egui::IconData::default()
    } else {
        eframe::icon_data::from_png_bytes(include_bytes!("../data/icon.png")).expect("a PNG")
    };
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon)
            .with_inner_size(if screenshot.is_none() { latent::app::window_size() } else { [1280.0, 860.0] })
            .with_min_inner_size([720.0, 520.0]),
        ..Default::default()
    };
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        if let Some(backends) = backends {
            setup.instance_descriptor.backends = backends;
        }
        setup.device_descriptor = Arc::new(latent::gpu::device_needs);
    }
    if let Some(early) = &early {
        let (device, queue) = early.device();
        options.wgpu_options.wgpu_setup = egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting {
            instance: early.instance.clone(),
            adapter: early.adapter.clone(),
            device: device.clone(),
            queue: queue.clone(),
        });
    }
    let start: eframe::AppCreator =
        Box::new(|cc| Ok(Box::new(App::new(cc, file, screenshot, early))));
    #[cfg(target_os = "macos")]
    {
        // The same as below, but with something to do in between.
        let events = winit::event_loop::EventLoop::with_user_event().build()?;
        latent::mac::prepare();
        let mut program = eframe::create_native("Latent", options, start, &events);
        events.run_app(&mut program)?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    eframe::run_native("Latent", options, start)
}
