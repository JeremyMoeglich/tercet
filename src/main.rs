#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod document;
mod files;
mod find;
mod git;
mod gutter;
mod history;
mod icons;
mod jobs;
mod json;
mod language;
mod lsp;
mod minimap;
mod moves;
mod pages;
mod paint;
mod reveal;
mod revisions;
mod scroll;
mod search;
mod selection;
mod text_menu;
mod theme;
mod track;
mod transfer;
mod tree;
mod view;
mod watch;
#[cfg(windows)]
mod windows_file;
mod wrap;
#[cfg(target_os = "linux")]
mod xclipboard;

use anyhow::{Result, bail};
use eframe::{egui, egui_wgpu};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

fn root(path: &Path) -> Result<PathBuf> {
    Ok(git::line(path, &["rev-parse", "--show-toplevel"])?.into())
}

// Prevent console windows from flashing for background Git and LSP commands.
fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(std::process::Stdio::null());
    cmd
}

fn main() -> Result<()> {
    let mut repo = std::env::current_dir()?;
    let mut base = None;
    let mut target = String::new();
    let mut direct = false;
    let mut inspect = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("tercet {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--base" => {
                base = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("Expected a base revision"))?,
                )
            }
            "--target" => {
                target = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Expected a target revision"))?
            }
            "--direct" => direct = true,
            "--inspect" => inspect = true,
            "-h" | "--help" => {
                println!(
                    "tercet [repository] [--base REF] [--target REF] [--direct] [--inspect] [--version]"
                );
                return Ok(());
            }
            _ if arg.starts_with('-') => bail!("Unknown option {arg}"),
            _ => repo = arg.into(),
        }
    }
    let repo = root(&repo).unwrap_or(repo);
    let mut cmp = app::remembered(&repo);
    if base.is_some() || !target.is_empty() || direct {
        cmp.base = base.unwrap_or(cmp.base);
        cmp.target = target;
        cmp.qualify(&repo);
        if direct && git::branch_ref(&cmp.base) {
            cmp.base = git::resolve(&repo, &cmp.base)?;
        }
    }
    if inspect {
        cmp.qualify(&repo);
        let start = std::time::Instant::now();
        let s = git::index(&repo, &cmp)?;
        let t = tree::Filter::default().build(&s, &Default::default());
        let all = tree::Filter {
            all: true,
            ..Default::default()
        }
        .folder(&repo, &Default::default(), || false);
        println!(
            "{} Git paths, {} changes, {} changed rows / {} disk rows in {:.2?}",
            s.files.len(),
            s.changes.len(),
            t.rows(&Default::default(), false).len(),
            all.rows(&Default::default(), true).len(),
            start.elapsed()
        );
        let stats = git::stats(&s)?;
        println!("{} counts in {:.2?} total", stats.len(), start.elapsed());
        return Ok(());
    }
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = wgpu::Backends::PRIMARY;
    setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
        adapters
            .iter()
            .filter(|a| surface.is_none_or(|s| a.is_surface_supported(s)))
            .filter(|a| {
                matches!(
                    a.get_info().device_type,
                    wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
                )
            })
            .min_by_key(|a| a.get_info().device_type != wgpu::DeviceType::DiscreteGpu)
            .cloned()
            .ok_or_else(|| {
                "Tercet needs a hardware graphics adapter (Vulkan, DirectX 12 or Metal)".into()
            })
    }));
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/128.png"))?;
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("tercet")
            .with_icon(icon)
            .with_title(app::project_name(&repo))
            .with_inner_size([1370., 860.])
            .with_min_inner_size([850., 480.]),
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
            ..Default::default()
        },
        ..Default::default()
    };
    eframe::run_native(
        "Tercet",
        opts,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, repo, cmp)?))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(test)]
mod tests;
