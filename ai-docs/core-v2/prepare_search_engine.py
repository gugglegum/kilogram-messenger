"""Build the isolated Windows research DLL, never shipped or installed."""
import argparse
from hashlib import sha256
from pathlib import Path
from zipfile import ZipFile

SOURCE = "426d5f6c1800f6da21bb2f6b8c1ec8f7cd219b48bc4d54319859e5c345444c0f"
COUNTERS = """
static unsigned long long study_counts[5];
__declspec(dllexport) unsigned long long study_counter(int i) {
  return (i>=0 && i<5) ? study_counts[i] : 0;
}
"""


def instrument(archive, target):
    if sha256(archive.read_bytes()).hexdigest() != SOURCE:
        raise ValueError("unexpected upstream archive")
    with ZipFile(archive) as z:
        source = z.read("sqlite3mc_amalgamation.c").decode("utf-8").replace("\r\n", "\n")
    # Only for a single-threaded, single-connection experiment. Measure
    # bytes requested at the Windows VFS, including headers and rewrites.
    for name, meter in (("Write", "study_counts[0]+=amt; study_counts[1]++;"),
                        ("Sync", "study_counts[2]++;"),
                        ("Read", "study_counts[3]+=amt; study_counts[4]++;")):
        signature = "static int win" + name + "("
        if source.count(signature) != 1:
            raise ValueError(signature)
        pos = source.index("{", source.index(signature)) + 1
        source = source[:pos] + "\n  " + meter + "\n" + source[pos:]
    with target.open("x", encoding="utf-8", newline="\n") as f:
        f.write("#define SQLITE_API __declspec(dllexport)\n" + COUNTERS + source)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("archive", type=Path)
    cli.add_argument("target", type=Path)
    args = cli.parse_args()
    instrument(args.archive, args.target)
