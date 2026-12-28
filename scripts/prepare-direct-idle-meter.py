"""Build inputs for an opt-in Direct idle meter. No application profile or packet content.

Use an empty directory under .tmp, outside the active Cargo graph. Compile the
copy offline with direct-diagnostics and the ordinary verification target dir.
Only run idle-check at the stable diagnostic path. The shipping build has no
Mio patch. A second run can share this exact meter via --reuse-meter.
"""
import argparse
import hashlib
import os
from pathlib import Path
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
MIO = "mio-1.2.2"
SHA = "30d65c71f1ce40ab09135ce117d742b9f8a19ff91a41a8b57ed50bc2de59c427"


def require(ok, label):
    if not ok:
        raise ValueError(label)


def put(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as f:
        f.write(data)


def within_tmp(path):
    resolved = path.resolve()
    require((ROOT / ".tmp").resolve() in resolved.parents, "expected scratch path")
    return resolved


def meter_files():
    cargo = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    source = next((cargo / "registry/cache").glob("*/" + MIO + ".crate"))
    require(hashlib.sha256(source.read_bytes()).hexdigest() == SHA, "Mio archive")
    with tarfile.open(source, "r:gz") as archive:
        for entry in archive:
            if not entry.isfile():
                continue
            name = Path(entry.name).relative_to(MIO)
            require(not name.is_absolute() and ".." not in name.parts, "archive path")
            data = archive.extractfile(entry).read()
            if name == Path("src/lib.rs"):
                data += b"""
/// TCP write/read and UDP DNS send/receive bytes completed by this process.
pub static KG_METER: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];
"""
            if name == Path("src/net/tcp/stream.rs"):
                for idx, op in enumerate(("write", "read")):
                    for suffix in ("(buf)", "_vectored(bufs)"):
                        expr = f"self.inner.do_io(|mut inner| inner.{op}{suffix})".encode()
                        require(data.count(expr) == 2, "TCP read/write path")
                        data = data.replace(expr, expr + (
                            ".inspect(|n| { crate::KG_METER[%d].fetch_add(*n as u64, "
                            "std::sync::atomic::Ordering::Relaxed); })" % idx
                        ).encode())
            if name == Path("src/net/udp.rs"):
                # QUIC and STUN already have their own socket counters.
                for method, check, amount, idx in [
                    ("send_to(buf, target)", "target.port()==53", "*n", 2),
                    ("recv_from(buf)", "n.1.port()==53", "n.0", 3),
                    ("send(buf)", "self.peer_addr().is_ok_and(|a| a.port()==53)", "*n", 2),
                    ("recv(buf)", "self.peer_addr().is_ok_and(|a| a.port()==53)", "*n", 3),
                ]:
                    expr = f"self.inner.do_io(|inner| inner.{method})".encode()
                    require(data.count(expr) == 1, method)
                    data = data.replace(expr, expr + (
                        ".inspect(|n| { if %s { crate::KG_METER[%d].fetch_add(%s as u64, "
                        "std::sync::atomic::Ordering::Relaxed); } })" % (check, idx, amount)
                    ).encode())
            yield name, data


def prepare(dest, reuse):
    dest = within_tmp(dest)
    dest.mkdir(parents=True, exist_ok=False)
    meter = within_tmp(reuse) if reuse else dest / "meter"
    for name, data in meter_files():
        if reuse:
            require((meter / name).read_bytes() == data, "meter mismatch")
        else:
            put(meter / name, data)
    lock = (ROOT / "Cargo.lock").read_bytes()
    require([p.get("checksum") for p in tomllib.loads(lock.decode())["package"]
             if p["name"] == "mio"] == [SHA], "lock pin")
    put(dest / "Cargo.lock", lock)
    main = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    main += '\n[patch.crates-io]\nmio = { path = "' + meter.as_posix() + '" }\n'
    put(dest / "Cargo.toml", main.encode())
    for name in [*tomllib.loads(main)["workspace"]["members"], "crates/vendor/iroh-1.7.0"]:
        here = ROOT / name
        paths = [here / "Cargo.toml", here / "build.rs", here / "README.md"]
        for sub in ("src", "examples"):
            paths.extend((here / sub).rglob("*"))
        for path in paths:
            if not path.is_file():
                continue
            data = path.read_bytes()
            if name == "crates/kilogram-core-v2" and path.name == "Cargo.toml":
                data = data.replace(b"\n[dependencies]", b'\n[dependencies]\nmio = "=1.2.2"')
            if path.name == "diagnostics.rs" and path.parent.name == "direct":
                marker = b'"event":"idle",'
                require(data.count(marker) == 1, "idle sampler")
                data = data.replace(marker, marker + b"""
            "io":mio::KG_METER.each_ref().map(|n| n.load(std::sync::atomic::Ordering::Relaxed)),""")
            put(dest / path.relative_to(ROOT), data)
    print("prepared", dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("dest", type=Path)
    parser.add_argument("--reuse-meter", type=Path)
    args = parser.parse_args()
    prepare(args.dest, args.reuse_meter)
