"""Build release archives from locked Cargo builds. Run from the workspace root."""

import json
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib
from pathlib import Path

assets = Path("assets")
stage = Path("target/package-tercet")
dist = Path("dist")
version = tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]


def run(*args):
    subprocess.run(args, check=True)


def output(*args):
    return subprocess.check_output(args, encoding="utf-8").strip()


def notices(target, destination):
    metadata = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                                 "--filter-platform", target))
    texts = {}
    packages = []
    for package in metadata["packages"]:
        if package["id"] in metadata["workspace_members"]:
            continue
        name = f"{package['name']} {package['version']}"
        packages.append(f"{name} • {package['license'] or 'see license text'}")
        root = Path(package["manifest_path"]).parent
        # A repository of many packages has its license at the top.
        if (package["source"] or "").startswith("git+") and not any(root.glob("LICENSE*")):
            root = next((top for top in root.parents if any(top.glob("LICENSE*"))), root)
        for path in sorted(root.iterdir()):
            if path.is_file() and path.name.lower().startswith(("license", "licence", "notice", "copying")):
                text = path.read_text(encoding="utf-8-sig", errors="replace").strip()
                texts.setdefault(text, []).append(name)
        if bundled := {"epaint_default_fonts": "fonts/*.txt", "onig_sys": "oniguruma/COPYING"}.get(package["name"]):
            for path in sorted(root.glob(bundled)):
                texts.setdefault(path.read_text(encoding="utf-8").strip(), []).append(name)
    apache = Path("LICENSE-APACHE").read_text(encoding="utf-8").strip()
    texts.setdefault(apache, []).append("SchemaStore package.json and tsconfig.json schemas")
    for name in ("Lucide", "Material", "Noto", "Syntaxes", "wuff"):
        texts[(assets / f"LICENSE-{name}").read_text(encoding="utf-8")] = [name]
    with (destination / "THIRD-PARTY.txt").open("w", encoding="utf-8") as f:
        print("Cargo dependencies and bundled assets", *packages, sep="\n", file=f)
        for text, names in texts.items():
            print("\n" + ", ".join(names), text, sep="\n\n", file=f)


def macos(app):
    contents = app / "Contents"
    resources = contents / "Resources"
    resources.mkdir(parents=True)
    (contents / "MacOS").mkdir()
    exe = contents / "MacOS/tercet"
    run("lipo", "-create", "target/x86_64-apple-darwin/release/tercet",
        "target/aarch64-apple-darwin/release/tercet", "-output", exe)
    run("lipo", exe, "-verify_arch", "arm64", "x86_64")
    icons = stage / "tercet.iconset"
    icons.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale in (1, 2):
            suffix = "@2x" if scale == 2 else ""
            run("rsvg-convert", "-w", str(size * scale), "-o",
                icons / f"icon_{size}x{size}{suffix}.png", assets / "icon/tercet.svg")
    run("iconutil", "-c", "icns", icons, "-o", resources / "tercet.icns")
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": "com.github.JeremyMoeglich.tercet",
        "CFBundleName": "Tercet", "CFBundleExecutable": "tercet", "CFBundlePackageType": "APPL",
        "CFBundleIconFile": "tercet.icns", "CFBundleVersion": version,
        "CFBundleShortVersionString": version, "NSHighResolutionCapable": True,
    }))
    return resources, exe


def self_contained(exe):
    """Stop if the program needs something a clean machine doesn't have."""
    content = exe.read_bytes()
    if b"VCRUNTIME140" in content:
        sys.exit("The Windows build needs the Visual C++ redistributable")
    glibc = max(map(int, re.findall(rb"\0GLIBC_2\.(\d+)(?=[.\0])", content)), default=0)
    if glibc > 34:
        sys.exit(f"The Linux build needs glibc 2.{glibc}. README.md promises 2.34")


def package(tag):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version) or tag != f"v{version}":
        sys.exit(f"Expected tag v{version}, got {tag}")
    target = output("rustc", "-vV").split("host: ")[1].splitlines()[0]
    system = platform.system()
    arch = {"x86_64": "x64", "aarch64": "arm64"}[target.split("-")[0]]
    name = f"tercet-{version}"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)
    dist.mkdir(exist_ok=True)
    if system == "Darwin":
        app = stage / "tercet.app"
        destination, exe = macos(app)
    else:
        destination = stage
        exe = stage / ("tercet.exe" if system == "Windows" else "tercet")
        shutil.copy2(Path("target/release") / exe.name, exe)
    self_contained(exe)
    if output(exe.resolve(), "--version") != f"tercet {version}":
        sys.exit("Wrong version in packaged executable")
    summary = output(exe.resolve(), ".", "--base", "HEAD", "--target", "HEAD", "--inspect")
    if not re.match(r"^\d+ Git paths, 0 changes,", summary):
        sys.exit(f"Packaged Git scan failed: {summary}")
    for doc in ("LICENSE-APACHE", "LICENSE-MIT", "README.md"):
        shutil.copy(doc, destination)
    shutil.copytree("docs", destination / "docs")
    notices(target, destination)
    if system == "Linux":
        shutil.copy(assets / "tercet.desktop", stage)
        shutil.copytree(assets / "icon", stage / "icons", ignore=shutil.ignore_patterns("*.ico", "*.svg"))
        shutil.copy("packaging/install.sh", stage)
        with tarfile.open(dist / f"{name}-linux-{arch}.tar.gz", "w:gz") as archive:
            archive.add(stage, arcname=name)
    elif system == "Windows":
        shutil.make_archive(str(dist / f"{name}-windows-{arch}-portable"), "zip", stage)
        run(shutil.which("ISCC.exe") or r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe", f"/DVersion={version}", "packaging/windows.iss")
    elif system == "Darwin":
        run("codesign", "--force", "--sign", "-", app)
        run("codesign", "--verify", "--strict", app)
        run("ditto", "-c", "-k", "--keepParent", app, dist / f"{name}-macos-universal.zip")
    else:
        sys.exit(f"Unsupported system {system}")


if __name__ == "__main__":
    package(sys.argv[1])
