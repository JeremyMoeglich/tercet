#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod checkout;
mod desktop;
mod diff;
mod document;
mod files;
mod find;
mod git;
mod gutter;
mod history;
mod icons;
mod jobs;
mod json;
mod keys;
mod language;
mod lsp;
mod marks;
mod minimap;
mod moves;
mod pages;
mod paint;
mod process;
mod remote;
mod revisions;
mod scope;
mod scroll;
mod search;
mod selection;
mod table;
mod text_menu;
mod theme;
mod track;
mod transfer;
mod tree;
mod view;
mod watch;
#[cfg(windows)]
mod windows_file;
mod work;
mod wrap;
#[cfg(target_os = "linux")]
mod xclipboard;

use anyhow::{Result, bail};
use eframe::{egui, egui_wgpu};
use process::command;
use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
    sync::Arc,
};

fn repository(path: &Path) -> Result<PathBuf> {
    Ok(git::line(path, &["rev-parse", "--show-toplevel"])?.into())
}

// A folder is enough to browse files. Git is only needed for a range.
fn project(path: &Path, folder: bool) -> Result<scope::Location> {
    #[cfg(windows)]
    use dunce::canonicalize;
    #[cfg(not(windows))]
    use std::fs::canonicalize;

    anyhow::ensure!(path.is_dir(), "Expected a folder · {}", path.display());
    if !folder {
        match repository(path) {
            Ok(root) => return Ok(app::remembered(root)),
            // Keep a repository a project even if Git cannot start. A retry
            // can then restore its comparison without reopening the folder.
            Err(e) if e.is::<git::Unavailable>() && path.join(".git").exists() => {
                return Ok(app::remembered(canonicalize(path)?));
            }
            _ => {}
        }
    }
    std::fs::read_dir(path)?;
    Ok(scope::Location::local(canonicalize(path)?, None))
}

fn main() -> Result<()> {
    let mut directory = None;
    let mut folder = false;
    let mut prefix = String::new();
    let mut base = None;
    let mut target = String::new();
    let mut local = None;
    let mut single = None;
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
            "--commit" | "--snapshot" => {
                anyhow::ensure!(single.is_none(), "Choose one commit or snapshot");
                let rev = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Expected a revision"))?;
                single = Some((arg, rev));
            }
            "--staged" | "--unstaged" | "--working" => {
                anyhow::ensure!(local.is_none(), "Choose one working comparison");
                local = Some(match arg.as_str() {
                    "--staged" => git::Local::Staged,
                    "--unstaged" => git::Local::Unstaged,
                    _ => git::Local::All,
                });
            }
            "--instance-path" => {
                prefix = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Expected installation path"))?
            }
            "--folder" => folder = true,
            "--direct" => direct = true,
            "--inspect" => inspect = true,
            "-h" | "--help" => {
                println!(
                    "tercet [DIRECTORY] [VIEW] [--inspect]
tercet URL [--instance-path /gitlab] [--inspect]

Open a project or a hosted review. A directory remembers its last comparison.
Choose a view to override it.

  --folder          Browse this directory, even inside a Git worktree
  --snapshot REF    Browse the files at a branch, tag or commit
  --commit REF      Compare one commit with its first parent
  --working         Compare HEAD with the working tree, including untracked files
  --staged          Compare HEAD (or --base REF) with the staging area
  --unstaged        Compare the staging area with the working tree

  --base REF        Start at this revision or the fork with this branch
  --target REF      End at this revision instead of the working tree
  --direct          Start at the branch tip instead of its fork

Omit --base to use the default branch. For example, --target feature shows
that branch's committed changes without switching the checkout.

  --inspect         Print a summary without opening a window
  --version         Print the installed version"
                );
                return Ok(());
            }
            _ if arg.starts_with('-') => bail!("Unknown option {arg}"),
            _ if directory.is_some() => bail!("Expected one folder or review URL"),
            _ => directory = Some(PathBuf::from(arg)),
        }
    }
    if let Some(url) = directory
        .as_deref()
        .and_then(Path::to_str)
        .filter(|s| s.starts_with("https://"))
    {
        anyhow::ensure!(
            !folder
                && base.is_none()
                && target.is_empty()
                && local.is_none()
                && single.is_none()
                && !direct,
            "Use a review, branch or commit URL on its own"
        );
        let link = remote::Link::parse(url)?;
        let remote = link.remote(&prefix)?;
        if inspect {
            let session = remote::Session::default();
            let s = session.load(&remote, None, None, || false)?.unwrap();
            if let Some(source) = &link.source
                && !source.path.is_empty()
            {
                anyhow::ensure!(
                    s.files.binary_search(&source.path).is_ok() || source.folder(&s.files),
                    "Path missing at this commit · {}",
                    source.path
                );
                println!("{}", source.path);
            }
            let counts = git::stats(&s)?;
            println!(
                "{} · {} Git paths, {} changes, {} counts",
                remote.url(),
                s.files.len(),
                s.changes.len(),
                counts.len()
            );
            println!("{} → {}", s.left, s.right.as_deref().unwrap_or_default());
            for (p, c) in &s.changes {
                println!("{}  {p}", c.kind);
            }
            return Ok(());
        }
        return run(scope::Location::Remote { remote }, link.source);
    }
    anyhow::ensure!(prefix.is_empty(), "--instance-path requires a remote URL");
    let explicit = directory.is_some() || folder;
    let path = directory.unwrap_or(std::env::current_dir()?);
    let range = local.is_some() || base.is_some() || !target.is_empty() || direct;
    let location = if single.is_none() && !range {
        let loc = project(&path, folder)?;
        if !inspect && !explicit && loc.folder() {
            scope::Location::local(PathBuf::new(), None)
        } else {
            loc
        }
    } else {
        // Supplying a revision must be reproducible, independent of the
        // comparison or hosted checkout last opened in this directory.
        anyhow::ensure!(!folder, "--folder cannot be combined with Git revisions");
        let root = repository(&path)
            .map_err(|e| anyhow::anyhow!("Git revisions require a repository · {e}"))?;
        let mut cmp = if let Some((flag, rev)) = single {
            anyhow::ensure!(!range, "Use {flag} REF on its own in a Git repository");
            if flag == "--snapshot" {
                git::Compare::snapshot(rev)
            } else {
                git::Compare::commit(git::resolve(&root, &rev)?)
            }
        } else if let Some(local) = local {
            anyhow::ensure!(
                target.is_empty() && (base.is_none() || local == git::Local::Staged),
                "Use --staged with an optional --base, or --unstaged or --working on its own"
            );
            let mut cmp = local.comparison();
            if let Some(base) = base {
                cmp.base = base;
            }
            cmp
        } else if let Some(base) = base {
            git::Compare { base, target }
        } else if direct {
            git::Compare {
                base: git::Mainline::read(&root, &|| false).default_ref(),
                target,
            }
        } else {
            git::Compare::through(target)
        };
        if direct {
            cmp.qualify(&root);
            if git::branch_ref(&cmp.base) {
                cmp.base = git::resolve(&root, &cmp.base)?;
            }
        }
        scope::Location::local(root, Some(cmp))
    };
    if !inspect {
        return run(location, None);
    }
    let repo = location.root().unwrap();
    let start = std::time::Instant::now();
    let all = tree::Filter::default().folder(repo, &Default::default(), || false, |_| {});
    let rows = all.rows(&Default::default(), true).len();
    let Some(mut cmp) = location.comparison().cloned() else {
        println!("{rows} disk rows in {:.2?}", start.elapsed());
        return Ok(());
    };
    cmp.qualify(repo);
    let s = git::index(repo, &cmp)?;
    let t = tree::Filter::default().build(&s, &Default::default(), &Default::default());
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
    Ok(())
}

fn run(location: scope::Location, source: Option<remote::Source>) -> Result<()> {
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
            .ok_or_else(|| "No hardware graphics adapter can display this window".into())
    }));
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon/128.png"))?;
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("tercet")
            .with_icon(icon)
            .with_title(location.name())
            .with_inner_size([1370., 860.])
            .with_min_inner_size([850., 480.]),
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
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, location, source)?))),
    )
    .map_err(|error| {
        if !matches!(error, eframe::Error::Wgpu(_)) {
            return anyhow::anyhow!("{error}");
        }
        let api = if cfg!(target_os = "macos") {
            "Metal"
        } else if cfg!(windows) {
            "DirectX 12 or Vulkan"
        } else {
            "Vulkan"
        };
        let help = format!(
            "Tercet needs a GPU with {api} support. Check that the graphics driver is installed and this session can use it."
        );
        if !std::io::stderr().is_terminal() {
            rfd::MessageDialog::new()
                .set_title("Tercet could not open a window")
                .set_level(rfd::MessageLevel::Error)
                .set_description(&help)
                .show();
        }
        anyhow::anyhow!("{help}\n{error}")
    })
}

#[cfg(test)]
mod tests;
