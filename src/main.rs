#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod cli;
mod config;
mod desktop;
mod diff;
mod document;
mod drops;
mod find;
mod font;
mod format;
mod formatted;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod glibc;
mod gutter;
mod ibm_i;
mod icons;
mod jobs;
mod json;
mod keys;
mod language;
mod levels;
mod links;
mod lsp;
mod markdown;
mod marks;
mod minimap;
mod moves;
mod open;
mod overlap;
mod pages;
mod paint;
mod preferences;
mod raise;
mod repeats;
mod sandbox;
mod scroll;
mod search;
mod selection;
mod ssh;
mod stdio;
mod symbols;
mod table;
mod text_menu;
mod theme;
mod track;
mod transfer;
mod tree;
mod usage;
mod view;
mod words;
mod work;
mod wrap;
#[cfg(target_os = "linux")]
mod xclipboard;

use anyhow::Result;
use eframe::{egui, egui_wgpu};
use std::{io::IsTerminal, process::ExitCode, sync::Arc};
#[cfg(windows)]
use tercet_repo::windows_file;
use tercet_repo::{
    checkout, claim, files, git, history, host, location, pair, process, process::command, remote,
    revisions, scratch, watch,
};

// A terminal on Windows doesn't connect a graphical program by itself. Do it
// only to print and exit, since closing the terminal ends what it is connected to.
#[cfg(windows)]
fn connect_terminal() {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: this takes no pointers. It fails if nothing is there.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
#[cfg(not(windows))]
fn connect_terminal() {}

fn main() -> ExitCode {
    #[cfg(unix)]
    process::complete_path();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // For another Tercet, which waits for the answer.
    if let Some(code) = sandbox::role(&args) {
        return code;
    }
    if let [flag, language] = &args[..]
        && flag == formatted::oxc::FLAG
    {
        return match formatted::oxc::serve(&language.to_string_lossy()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error:#}");
                ExitCode::from(2)
            }
        };
    }
    git::trust(levels::host);
    let window = !cli::prints(&args);
    if !window {
        connect_terminal();
    }
    let result = cli::parse(args).and_then(|opening| match opening {
        Some(opening) => start(opening),
        None => Ok(()),
    });
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    connect_terminal();
    let error = format!("{error:#}");
    eprintln!("{error}");
    if window && !std::io::stderr().is_terminal() {
        desktop::alert("Tercet could not open this", &error);
    }
    ExitCode::FAILURE
}

// Bring forward the window that already has this place, or open one.
fn start(opening: cli::Opening) -> Result<()> {
    let cli::Opening {
        location,
        mut request,
        project,
    } = opening;
    match reserve(&location, &mut request)? {
        Some(held) => run(app::Start {
            location,
            held,
            file: request.file,
            source: request.source,
            project,
            icons: std::thread::spawn(icons::Sheet::draw),
        }),
        None => Ok(()),
    }
}

fn reserve(
    location: &location::Location,
    request: &mut claim::Request,
) -> Result<Option<app::Held>> {
    let registry = match claim::Registry::open(config::windows(), raise::displays()) {
        Ok(registry) => registry,
        // Reading files is still useful without finding other windows.
        Err(e) => {
            eprintln!("Could not look for other windows · {e:#}");
            return Ok(Some((None, None)));
        }
    };
    if location.empty() {
        return Ok(Some((Some(registry), None)));
    }
    let mut claim = registry.claim(&request.place)?;
    if claim.is_none() {
        raise::reach()?;
        request.token = raise::borrow();
        claim = registry.take(request, &location.name())?;
        if claim.is_none() {
            return Ok(None);
        }
    }
    Ok(Some((Some(registry), claim)))
}

fn run(start: app::Start) -> Result<()> {
    std::thread::spawn(|| {
        scratch::sweep();
        sandbox::sweep();
    });
    let mut start = Some(start);
    let mut result = open(wgpu::Backends::PRIMARY, &mut start);
    // Many Linux machines without a GPU can draw with OpenGL but have no
    // Vulkan driver. Some Vulkan drivers can't draw on a forwarded display.
    if cfg!(target_os = "linux") && start.is_some() && matches!(result, Err(eframe::Error::Wgpu(_)))
    {
        result = open(wgpu::Backends::GL, &mut start);
    }
    result.map_err(|error| {
        let text = error.to_string();
        // The window library starts with a line of its own source.
        let detail = text.rsplit_once(".rs:").map_or(&*text, |(_, rest)| {
            rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == ':').trim()
        });
        let help = if matches!(error, eframe::Error::WinitEventLoop(_)) && cfg!(target_os = "linux") {
            raise::NO_DISPLAY
        } else if !matches!(error, eframe::Error::Wgpu(_)) {
            return anyhow::anyhow!("{detail}");
        } else if cfg!(target_os = "macos") {
            "Tercet needs Metal."
        } else if cfg!(windows) {
            "Tercet needs DirectX 12 or Vulkan. Check that the graphics driver is installed."
        } else {
            "Tercet needs Vulkan or OpenGL. Without a GPU, install Mesa’s software driver. It is in mesa-vulkan-drivers on Debian, Ubuntu and Fedora and vulkan-swrast on Arch."
        };
        anyhow::anyhow!("{help}\n\n{detail}")
    })
}

fn open(backends: wgpu::Backends, start: &mut Option<app::Start>) -> eframe::Result {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = backends;
    setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
        adapters
            .iter()
            .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
            .min_by_key(|a| match a.get_info().device_type {
                wgpu::DeviceType::DiscreteGpu => 0,
                wgpu::DeviceType::IntegratedGpu => 1,
                wgpu::DeviceType::VirtualGpu => 2,
                wgpu::DeviceType::Other => 3,
                wgpu::DeviceType::Cpu => 4,
            })
            .cloned()
            .ok_or_else(|| "No graphics driver can display this window".into())
    }));
    // Large images need more than what drawing the window asks for.
    let device = setup.device_descriptor.clone();
    setup.device_descriptor = Arc::new(move |adapter| {
        let mut device = device(adapter);
        device.required_limits.max_texture_dimension_2d = adapter.limits().max_texture_dimension_2d;
        device
    });
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/128.png"))
        .expect("the icon is a PNG");
    let title = start.as_ref().map(|s| s.location.name());
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("tercet")
            .with_icon(icon)
            .with_title(title.unwrap_or_default())
            .with_inner_size([1370., 860.])
            .with_min_inner_size([850., 480.])
            .with_decorations(!app::frame::OWN),
        wgpu_options: egui_wgpu::WgpuConfiguration {
            surface: egui_wgpu::SurfaceConfig::LOW_LATENCY,
            wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "Tercet",
        opts,
        Box::new(move |cc| {
            let start = start.take().expect("a window opens once");
            Ok(Box::new(app::App::new(cc, start)?))
        }),
    )
}

#[cfg(test)]
mod tests;
