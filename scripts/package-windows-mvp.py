"""Package only the friends build, public notices and user instructions."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import struct
import tomllib
import zipfile


ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "apps/kilogram-gpui"
TARGET = "x86_64-pc-windows-msvc"


def graph(desktop):
    args = ["cargo"] + (["+1.100.0"] if desktop else [])
    args += ["tree", "--offline", "--locked", "--prefix", "none", "--target", TARGET,
             "--edges", "normal,build"]
    args += (["--manifest-path", str(APP / "Cargo.toml")] if desktop else
             ["-p", "kilogram-core-v2", "--features", "direct"])
    text = subprocess.check_output(args, cwd=ROOT, encoding="utf-8")
    return set(re.findall(r"^([a-zA-Z0-9_-]+) v(\S+)", text, re.M))


def check_icons(image, source):
    """The native GPUI bundle contains raw SVGs, including in verification builds."""
    names = ("check", "check-check", "clock", "menu", "send-horizontal", "search",
             "face-slightly-smiling", "ellipsis-vertical", "chevron-up", "chevron-down",
             "x", "pin", "arrow-left", "sun", "moon", "plus", "copy", "reply", "message-circle",
             "pencil", "user-plus", "user-minus", "paperclip", "download", "folder-open", "user")
    for name in names:
        svg = (source / "assets/icons" / (name + ".svg")).read_bytes()
        if not svg or svg not in image:
            raise ValueError(f"Portable GUI is missing embedded {name}.svg")


def notices(gui):
    registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/src"
    desktop, core = graph(True), graph(False)
    if not any(name == "gpui-kit-assets" for name, _ in desktop):
        raise ValueError("Missing GPUI icon source")
    output = ["Windows x64. Cargo dependencies (including build dependencies).",
              "Project sources: https://github.com/gugglegum/kilogram-messenger",
              "Local Kilogram crates are covered by LICENSE.", ""]
    texts = {}
    for name, version in sorted(desktop | core):
        if name in {"kilogram-core-v2", "kilogram-identity", "kilogram-crypto", "kilogram-gpui"}:
            continue
        if name == "iroh" and (name, version) in core:
            # Match the code we ship, including the local fork's notices.
            folder = ROOT / "crates/vendor" / f"iroh-{version}"
        else:
            folder = next((f / (name + "-" + version) for f in registry.iterdir()
                           if (f / (name + "-" + version) / "Cargo.toml").is_file()), None)
        if folder is None:
            raise RuntimeError(f"No sources for {name} {version}")
        info = tomllib.loads((folder / "Cargo.toml").read_text(encoding="utf-8"))["package"]
        files = [f for f in folder.iterdir() if f.is_file() and
                 f.name.lower().startswith(("licen", "copying", "notice", "copyright", "unlicense"))]
        if name == "gpui-kit-assets":
            check_icons(gui, folder)
        if name == "sqlcipher-src":
            files += [folder / "sqlcipher/LICENSE-sqlcipher", folder / "sqlcipher/LICENSE-libtomcrypt"]
        if name == "openssl-src":
            files.append(folder / "openssl/LICENSE.txt")
        refs = []
        for f in sorted(files):
            body = f.read_bytes().decode("utf-8-sig", "replace").replace("\r\n", "\n").strip()
            refs.append(str(texts.setdefault(body, len(texts) + 1)))
        parts = [key for key, items in [("GUI", desktop), ("Core", core)] if (name, version) in items]
        path = info.get("repository", f"https://crates.io/crates/{name}/{version}")
        if name == "iroh" and (name, version) in core:
            path += f" (Kilogram changes in crates/vendor/iroh-{version}, see UPSTREAM.md)"
        license_id = info.get("license", info.get("license-file", "see upstream"))
        output.append(f"{name} {version} ({', '.join(parts)}) | {license_id} | {path} | "
                      + (", ".join(refs) if refs else "see original crate"))
    for body, number in texts.items():
        output.extend(["", f"--- {number} ---", body])
    return "\n".join(output).encode("utf-8")


def imports(data):
    """List the DLL imports of an AMD64 PE32+ image in the kit manifest."""
    def u32(offset):
        return struct.unpack_from("<I", data, offset)[0]

    pe = u32(60)
    if data[pe:pe + 6] != b'PE\x00\x00\x64\x86' or data[pe + 24:pe + 26] != b'\x0b\x02':
        raise ValueError("expected Windows x64 PE32+")

    def offset(rva):
        start = pe + 24 + struct.unpack_from("<H", data, pe + 20)[0]
        for j in range(struct.unpack_from("<H", data, pe + 6)[0]):
            base, size, raw = struct.unpack_from("<3I", data, start + 40 * j + 12)
            if base <= rva < base + size:
                return rva - base + raw
        raise ValueError("invalid PE offset")

    imports_rva = u32(pe + 24 + 120)
    if not imports_rva:
        return
    table = offset(imports_rva)
    while u32(table + 12):
        start = offset(u32(table + 12))
        yield data[start:data.index(b'\0', start)].decode('ascii')
        table += 20


def digest(content):
    return hashlib.sha256(content).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    target = parser.parse_args().archive.resolve()
    if target.suffix.lower() != ".zip" or target.exists():
        raise ValueError("Choose a fresh .zip path")
    images = {"Kilogram.exe": APP / "target/verification/kilogram-gpui.exe",
              "Kilogram.Media.exe": APP / "target/verification/Kilogram.Media.exe",
              "kilogram-direct-v2.exe": ROOT / "target/verification/kilogram-direct-v2.exe"}
    files = {name: path.read_bytes() for name, path in images.items()}
    manifest = {"target": TARGET, "profile": "verification",
                "imports": {name: sorted(imports(data)) for name, data in files.items()}}
    if b"--trace-profile" in files["Kilogram.exe"] or b"--local-profile" in files["Kilogram.exe"]:
        raise ValueError("Rebuild GPUI without the lab feature")
    for name, source in {"README.txt": APP / "FRIENDS.txt",
                         "LICENSE": ROOT / "LICENSE",
                         "LICENSE-LUCIDE": APP / "LICENSE-LUCIDE"}.items():
        files[name] = source.read_bytes()
    files["THIRD-PARTY.txt"] = notices(files["Kilogram.exe"])
    manifest["sha256"] = {name: digest(raw) for name, raw in files.items()}
    files["SHA256.json"] = json.dumps(manifest, indent=2).encode("utf-8")
    target.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(target, "x", zipfile.ZIP_DEFLATED, compresslevel=2) as package:
        for name, data in files.items():
            package.writestr(name, data)
    with zipfile.ZipFile(target) as package:
        if package.namelist() != list(files) or any(package.read(k) != v for k, v in files.items()):
            raise ValueError("Archive verification failed")
    print(target.name, len(files), target.stat().st_size, digest(target.read_bytes()))
    for name in images:
        print(name, manifest["sha256"][name])


if __name__ == "__main__":
    main()
