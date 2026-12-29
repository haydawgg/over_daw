#!/usr/bin/env python3
"""Builds the OverDAW installers for the current platform.

    python3 scripts/package.py                 # host platform, default formats
    python3 scripts/package.py --target aarch64-apple-darwin
    python3 scripts/package.py --formats deb   # just one format

Outputs land in dist/<target>/:

- Linux:   .deb and .AppImage
- macOS:   .app (in a .zip) and .dmg
- Windows: NSIS setup .exe

Needs `cargo install cargo-packager --locked` (the version CI uses is in
.github/workflows/release.yml). Signing is optional; see packaging/README.md.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tomllib
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGING = ROOT / "packaging"
# Cargo binary name -> installed name. The engine finds the plug-in host by
# its own name next to the DAW executable, so that one keeps its name.
BINARIES = {"daw-ui": "overdaw", "overdaw-plugin-host": "overdaw-plugin-host"}
DEFAULT_FORMATS = {"linux": ["deb", "appimage"], "macos": ["app"], "windows": ["nsis"]}
# Cargo features per platform. JACK is loaded at runtime (dlopen), so the
# Linux packages still start on systems without JACK installed. ASIO is
# left out: its SDK has its own license terms (see packaging/README.md).
DEFAULT_FEATURES = {"linux": ["daw-ui/jack"], "macos": [], "windows": []}
# Neural Audio to MIDI: ONNX Runtime and three small models travel as files
# beside the app. Added where Microsoft publishes a runtime (not Intel Macs).
NEURAL_FEATURE = "daw-ui/bundled-neural"
NEURAL = json.loads((PACKAGING / "neural" / "manifest.json").read_text(encoding="utf-8"))


def run(cmd, **kwargs):
    print("+", " ".join(str(c) for c in cmd), flush=True)
    subprocess.run([str(c) for c in cmd], check=True, **kwargs)


def host_triple():
    out = subprocess.run(["rustc", "-vV"], check=True, capture_output=True, text=True, cwd=ROOT).stdout
    return next(line.split(": ", 1)[1] for line in out.splitlines() if line.startswith("host: "))


def platform_of(triple):
    if "windows" in triple:
        return "windows"
    if "apple" in triple:
        return "macos"
    return "linux"


def app_version():
    meta = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1"],
            check=True, capture_output=True, text=True, cwd=ROOT,
        ).stdout
    )
    return next(p["version"] for p in meta["packages"] if p["name"] == "daw-ui")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--target", help="Rust target triple (default: the host)")
    parser.add_argument("--formats", help="comma-separated cargo-packager formats")
    parser.add_argument("--features", help="comma-separated Cargo features (default: per platform)")
    parser.add_argument("--skip-build", action="store_true", help="package already-built release binaries")
    args = parser.parse_args()

    target = args.target or host_triple()
    platform = platform_of(target)
    formats = args.formats.split(",") if args.formats else DEFAULT_FORMATS[platform]
    features = args.features.split(",") if args.features is not None else list(DEFAULT_FEATURES[platform])
    if args.features is None and target in NEURAL["runtime"]:
        features.append(NEURAL_FEATURE)
    features = [f for f in features if f]
    exe = ".exe" if platform == "windows" else ""
    version = app_version()

    if not args.skip_build:
        cmd = ["cargo", "build", "--release", "--locked", "--target", target,
               "-p", "daw-ui", "-p", "daw-engine"]
        for name in BINARIES:
            cmd += ["--bin", name]
        if features:
            cmd += ["--features", ",".join(features)]
        env = dict(os.environ)
        if platform == "macos":
            # Match LSMinimumSystemVersion in Packager.toml.
            env.setdefault("MACOSX_DEPLOYMENT_TARGET", "11.0")
        run(cmd, cwd=ROOT, env=env)

    # Stage the binaries under their installed names.
    release_dir = ROOT / "target" / target / "release"
    stage = ROOT / "target" / target / "packaging" / "bin"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)
    for cargo_name, installed in BINARIES.items():
        shutil.copy2(release_dir / f"{cargo_name}{exe}", stage / f"{installed}{exe}")

    out_dir = ROOT / "dist" / target
    out_dir.mkdir(parents=True, exist_ok=True)

    # cargo-packager reads paths relative to its config file, so the
    # generated config sits next to Packager.toml (and is git-ignored).
    with open(PACKAGING / "Packager.toml", "rb") as f:
        config = tomllib.load(f)
    config["version"] = version
    config["binariesDir"] = str(stage)
    config["outDir"] = str(out_dir)
    config["formats"] = formats
    config["targetTriple"] = target
    identity = os.environ.get("APPLE_SIGNING_IDENTITY", "").strip()
    if platform == "macos" and identity:
        config.setdefault("macos", {})["signingIdentity"] = identity
    if NEURAL_FEATURE in features:
        folder, runtime = stage_neural(target)
        config["resources"].append({"src": str(folder), "target": "neural"})
        if platform == "macos":
            # Frameworks, so that a signed build signs the library too.
            config.setdefault("macos", {})["frameworks"] = [str(runtime)]
    if "appimage" in formats:
        prepare_appimage_tools(target)
    generated = PACKAGING / f".packager-{target}.json"
    generated.write_text(json.dumps(config, indent=2))
    run(["cargo", "packager", "--config", generated], cwd=ROOT)

    if platform == "macos" and "app" in formats:
        finish_macos(out_dir, config["productName"], version, target, signed=bool(identity))

    print("\nPackages in", out_dir)
    for path in sorted(out_dir.iterdir()):
        print("   ", path.name)


def fetch(url, sha256):
    """Downloads a pinned file once and returns its verified local copy."""
    cache = ROOT / "target" / "neural-downloads"
    cache.mkdir(parents=True, exist_ok=True)
    path = cache / f"{sha256[:16]}-{url.rsplit('/', 1)[1]}"
    if not path.exists():
        print("+ download", url, flush=True)
        with urllib.request.urlopen(url, timeout=120) as response:
            path.write_bytes(response.read())
    actual = hashlib.sha256(path.read_bytes()).hexdigest()
    if actual != sha256:
        path.unlink()
        sys.exit(f"{url}: expected SHA-256 {sha256}, got {actual}")
    return path


def stage_neural(target):
    """Collects ONNX Runtime, the models and their licenses.

    Returns the folder to install as `neural` and the runtime library. On
    macOS the library stays out of the folder (see `config["macos"]`).
    """
    stage = ROOT / "target" / target / "packaging" / "neural"
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)
    for model in NEURAL["models"]:
        shutil.copyfile(fetch(model["url"], model["sha256"]), stage / model["file"])
    shutil.copyfile(PACKAGING / "neural" / "NOTICES.txt", stage / "NOTICES.txt")
    shutil.copyfile(ROOT / "LICENSE-APACHE", stage / "LICENSE-APACHE")

    spec = NEURAL["runtime"][target]
    archive = fetch(spec["url"], spec["sha256"])
    macos = platform_of(target) == "macos"
    runtime = (stage.parent if macos else stage) / spec["installed"]
    root = archive.name.split("-", 1)[1].removesuffix(".zip").removesuffix(".tgz")
    wanted = {
        spec["library"]: runtime,
        "LICENSE": stage / "onnxruntime-LICENSE.txt",
        "ThirdPartyNotices.txt": stage / "onnxruntime-ThirdPartyNotices.txt",
    }
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as z:
            for name, dest in wanted.items():
                dest.write_bytes(z.read(f"{root}/{name}"))
    else:
        with tarfile.open(archive) as t:
            for name, dest in wanted.items():
                dest.write_bytes(t.extractfile(f"{root}/{name}").read())
    runtime.chmod(0o755)
    if platform_of(target) == "windows":
        for dll in visual_cpp_runtime():
            shutil.copyfile(dll, stage / dll.name)
    return stage, runtime


def visual_cpp_runtime():
    """The C++ libraries ONNX Runtime needs, from Visual Studio's redist folder."""
    vswhere = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    installs = subprocess.run(
        [str(vswhere), "-products", "*", "-latest", "-property", "installationPath"],
        check=True, capture_output=True, text=True,
    ).stdout.split("\n")
    crts = sorted(Path(installs[0].strip()).glob("VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT"))
    if not crts:
        sys.exit("Visual C++ redistributable files not found; install the Visual Studio C++ build tools")
    names = ["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll"]
    return [crts[-1] / name for name in names]


def prepare_appimage_tools(target):
    """Pre-fetches cargo-packager's AppRun with mode 0755.

    cargo-packager 0.11 downloads AppRun with mode 0764 and copies it into
    the AppDir, where the umask leaves 0744; current appimagetool refuses
    an AppRun that other users cannot execute. The packager reuses a file
    that is already in its cache, so put a world-executable one there.
    """
    arch = target.split("-", 1)[0]
    cache = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
    tools = cache / ".cargo-packager" / "AppImage"
    tools.mkdir(parents=True, exist_ok=True)
    apprun = tools / f"AppRun-{arch}"
    if not apprun.exists():
        url = f"https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/AppRun-{arch}"
        print("+ download", url, flush=True)
        with urllib.request.urlopen(url, timeout=120) as response:
            apprun.write_bytes(response.read())
    apprun.chmod(0o755)


def finish_macos(out_dir, product, version, target, signed):
    """Ad-hoc signs an unsigned app, then wraps it in a zip and a DMG.

    The DMG is made with hdiutil rather than cargo-packager's Finder
    script, which hangs on headless CI runners.
    """
    app = out_dir / f"{product}.app"
    if not signed:
        # Seals the bundle so macOS reports an unidentified developer
        # (which the person can allow) instead of a "damaged" app.
        run(["codesign", "--force", "--deep", "--sign", "-", app])
    run(["codesign", "--verify", "--deep", "--strict", app])
    arch = "aarch64" if target.startswith("aarch64") else "x64"
    stem = f"{product}_{version}_{arch}"
    zip_path = out_dir / f"{stem}.app.zip"
    zip_path.unlink(missing_ok=True)
    run(["ditto", "-c", "-k", "--keepParent", app, zip_path])
    staging = out_dir / "dmg-staging"
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir()
    run(["ditto", app, staging / app.name])
    (staging / "Applications").symlink_to("/Applications")
    dmg = out_dir / f"{stem}.dmg"
    dmg.unlink(missing_ok=True)
    run(["hdiutil", "create", "-volname", product, "-srcfolder", staging, "-ov", "-format", "UDZO", dmg])
    shutil.rmtree(staging)


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode or 1)
