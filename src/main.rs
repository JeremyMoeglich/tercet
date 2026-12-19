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

// A folder is enough to browse files. Git is only needed for a range.
fn project(path: &Path, folder: bool) -> Result<(PathBuf, Option<git::Compare>)> {
    anyhow::ensure!(path.is_dir(), "Expected a folder · {}", path.display());
    if !folder && let Ok(top) = git::line(path, &["rev-parse", "--show-toplevel"]) {
        let root = PathBuf::from(top);
        let cmp = app::remembered(&root);
        Ok((root, Some(cmp)))
    } else {
        std::fs::read_dir(path)?;
        Ok((path.canonicalize()?, None))
    }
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
    let mut directory = None;
    let mut folder = false;
    let mut base = None;
    let mut target = String::new();
    let mut local = None;
    let mut commit = None;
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
            "--commit" => {
                commit = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("Expected a commit"))?,
                )
            }
            "--staged" | "--unstaged" | "--working" => {
                anyhow::ensure!(local.is_none(), "Choose one working comparison");
                local = Some(match arg.as_str() {
                    "--staged" => git::Local::Staged,
                    "--unstaged" => git::Local::Unstaged,
                    _ => git::Local::All,
                });
            }
            "--folder" => folder = true,
            "--direct" => direct = true,
            "--inspect" => inspect = true,
            "-h" | "--help" => {
                println!(
                    "tercet [path] [--folder | --commit REF | --working | --staged | --unstaged | --base REF --target REF --direct] [--inspect] [--version]\n  --folder    Browse this exact directory, even inside a Git worktree\n  --commit    Only this commit, compared to its first parent\n  --working   HEAD to working tree, including untracked files\n  --staged    HEAD (or --base REF) to staged files\n  --unstaged  Staged files to working tree, including untracked files"
                );
                return Ok(());
            }
            _ if arg.starts_with('-') => bail!("Unknown option {arg}"),
            _ if directory.is_some() => bail!("Expected one folder"),
            _ => directory = Some(PathBuf::from(arg)),
        }
    }
    let explicit = directory.is_some() || folder;
    let (mut repo, mut comparison) =
        project(&directory.unwrap_or(std::env::current_dir()?), folder)?;
    if !explicit && comparison.is_none() && !inspect {
        repo.clear();
    }
    if let Some(rev) = commit {
        anyhow::ensure!(
            comparison.is_some()
                && local.is_none()
                && base.is_none()
                && target.is_empty()
                && !direct,
            "Use --commit REF on its own in a Git repository"
        );
        comparison = Some(git::Compare::commit(git::resolve(&repo, &rev)?));
    } else if local.is_some() || base.is_some() || !target.is_empty() || direct {
        let Some(cmp) = &mut comparison else {
            bail!("Git revisions require a repository")
        };
        if let Some(local) = local {
            anyhow::ensure!(
                target.is_empty() && (base.is_none() || local == git::Local::Staged),
                "Use --staged with an optional --base, or --unstaged or --working on its own"
            );
            *cmp = local.comparison();
        } else {
            if matches!(cmp.base.as_str(), git::INDEX | git::PARENT) {
                cmp.base = "HEAD".into();
            }
            cmp.target = target;
        }
        if let Some(base) = base {
            cmp.base = base;
        }
        cmp.qualify(&repo);
        if direct && git::branch_ref(&cmp.base) {
            cmp.base = git::resolve(&repo, &cmp.base)?;
        }
    }
    if inspect {
        let start = std::time::Instant::now();
        let all = tree::Filter::default().folder(&repo, &Default::default(), || false, |_| {});
        let rows = all.rows(&Default::default(), true).len();
        let Some(mut cmp) = comparison else {
            println!("{rows} disk rows in {:.2?}", start.elapsed());
            return Ok(());
        };
        cmp.qualify(&repo);
        let s = git::index(&repo, &cmp)?;
        let t = tree::Filter::default().build(&s, &Default::default());
        println!(
            "{} Git paths, {} changes, {} changed rows / {} disk rows in {:.2?}",
            s.files.len(),
            s.changes.len(),
            t.rows(&Default::default(), false).len(),
            rows,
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
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, repo, comparison)?))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(test)]
mod tests;
