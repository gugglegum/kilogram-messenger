"""Independent NTFS allocation and redb page counts for fresh 16-dialog fixtures."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import argparse

from direct_v2_cases import write
from windows_disk import allocation, cluster_size, clusters


def check(row):
    files = row["files"]
    meta = row["report"]
    assert files["closed"][0] == meta["closed"]
    assert files["profile"][0] == meta["verified"]
    for name in ("control", "packed"):
        assert files[name][0] == meta[name]["length"]
    native = meta["control"].get("native", False)
    if not native:
        assert meta["control"]["stored"] == meta["packed"]["stored"]
    assert meta["dialogs"] == 16 and len(meta["active"]) == 17
    journals = [v for k, v in files.items() if k.endswith((".kgj0", ".kgj1"))]
    blocks = [v for k, v in files.items() if k.endswith(".block")]
    queues = [v for k, v in files.items() if k.endswith(".kgw")]
    logs = [v for k, v in files.items() if k.endswith((".kgp0", ".kgp1"))]
    assert len(journals) == 32 and len(blocks) == len(queues) == 16
    if native:
        assert not logs and len(files) == 117
        indexes = [v for k, v in files.items() if k.endswith((".kgi0", ".kgi1"))]
        roots = [v for k, v in files.items() if len(Path(k).name) == 64]
        assert len(indexes) == 32 and len(roots) == 16 and files["profile.lock"][0] == 0
        live = journals + blocks + queues + indexes + roots + [files["profile.lock"]]
        assert len(live) + 4 == len(files)
    else:
        assert len(logs) == 2 and len(files) == 70
    counts = row["data_clusters"]
    assert counts.keys() == files.keys()
    for k, (_, allocated) in files.items():
        if counts[k]:
            assert counts[k] * row["cluster"] == allocated
        else:
            assert allocated < row["cluster"]

    def aggregate(items):
        return [sum(col) for col in zip(*items, strict=True)]
    if native:
        return dict(indexes=aggregate(indexes), roots=aggregate(roots), blocks=aggregate(blocks),
                    closed=aggregate(live + [files["closed"]]), packed=aggregate(live + [files["packed"]]))
    return dict(logs=aggregate(logs), journals=aggregate(journals), blocks=aggregate(blocks), queues=aggregate(queues),
                closed=aggregate(journals + blocks + queues + logs + [files["closed"]]),
                control=aggregate(journals + blocks + queues + logs + [files["control"]]),
                packed=aggregate(journals + blocks + queues + logs + [files["packed"]]))


def run(exe, root):
    root.mkdir(exist_ok=False)
    checksum = sha256(exe.read_bytes()).hexdigest()
    with TemporaryDirectory(dir=root, prefix="space-") as directory:
        for i in range(8):
            path = Path(directory) / str(i)
            result = subprocess.run([exe, path], check=True, stdout=subprocess.PIPE, timeout=90)
            files = {f.relative_to(path).as_posix(): allocation(f)
                     for f in path.rglob("*") if f.is_file()}
            row = dict(image=checksum, cluster=cluster_size(path), files=files,
                       data_clusters={k: clusters(path / k) for k in files},
                       report=json.loads(result.stdout))
            row["totals"] = check(row)
            write(root / f"{i}.json", row)
            print(i, row["totals"])
    assert checksum == sha256(exe.read_bytes()).hexdigest()


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("exe", type=Path)
    cli.add_argument("directory", type=Path)
    args = cli.parse_args()
    run(args.exe.resolve(strict=True), args.directory.resolve())
