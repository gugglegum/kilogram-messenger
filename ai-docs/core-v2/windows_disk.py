"""Read existing Windows raw disk counters and file allocations without admin changes."""
import ctypes as c
from ctypes import wintypes as w
from pathlib import Path
import time

pd = c.WinDLL("pdh", use_last_error=True)
kernel = c.WinDLL("kernel32", use_last_error=True)
handle = w.HANDLE
pointer = c.POINTER
u64 = c.c_ulonglong
word = w.DWORD


class Raw(c.Structure):
    _fields_ = [("status", word), ("stamp", w.FILETIME), ("first", c.c_longlong),
                ("second", c.c_longlong), ("multi", word)]


class Standard(c.Structure):
    _fields_ = [("allocated", c.c_longlong), ("size", c.c_longlong), ("links", word),
                ("deleting", c.c_ubyte), ("directory", c.c_ubyte)]


def bind(dll, name, result, *params):
    fn = getattr(dll, name)
    fn.argtypes = params
    fn.restype = result
    return fn


def check(status):
    if status:
        raise OSError(f"PDH status {status:#x}")


def require(ok):
    if not ok:
        raise c.WinError(c.get_last_error())


query = bind(pd, "PdhOpenQueryW", word, w.LPCWSTR, c.c_size_t, pointer(handle))
counter = bind(pd, "PdhAddEnglishCounterW", word, handle, w.LPCWSTR, c.c_size_t, pointer(handle))
sample = bind(pd, "PdhCollectQueryData", word, handle)
raw = bind(pd, "PdhGetRawCounterValue", word, handle, pointer(word), pointer(Raw))
close = bind(pd, "PdhCloseQuery", word, handle)
open_file = bind(kernel, "CreateFileW", handle, w.LPCWSTR, word, word, c.c_void_p, word, word, handle)
file_info = bind(kernel, "GetFileInformationByHandleEx", w.BOOL, handle, c.c_int, pointer(Standard), word)
close_file = bind(kernel, "CloseHandle", w.BOOL, handle)
free = bind(kernel, "GetDiskFreeSpaceW", w.BOOL, w.LPCWSTR, *([pointer(word)] * 4))
times = bind(kernel, "GetSystemTimes", w.BOOL, *([pointer(u64)] * 3))
control = bind(kernel, "DeviceIoControl", w.BOOL, handle, word, c.c_void_p, word,
               c.c_void_p, word, pointer(word), c.c_void_p)


def cluster_size(root):
    sectors, size = word(), word()
    require(free(Path(root).resolve().anchor, c.byref(sectors), c.byref(size), None, None))
    return sectors.value * size.value


def allocation(path):
    # FILE_READ_ATTRIBUTES, share read/write/delete, OPEN_EXISTING, FileStandardInfo.
    file = open_file(str(path), 0x80, 7, None, 3, 0, None)
    if file == handle(-1).value:
        raise c.WinError(c.get_last_error())
    try:
        info = Standard()
        require(file_info(file, 1, c.byref(info), c.sizeof(info)))
        if info.size != path.stat().st_size or info.links != 1 or info.directory:
            raise OSError("unexpected file identity")
        return [info.size, info.allocated]
    finally:
        require(close_file(file))


def clusters(path):
    """Nonresident data clusters for a small ordinary test file. No LCNs are logged."""
    file = open_file(str(path), 0x80, 7, None, 3, 0, None)
    if file == handle(-1).value:
        raise c.WinError(c.get_last_error())
    try:
        start, length = u64(), word()
        extents = (c.c_longlong * 2050)()
        # FSCTL_GET_RETRIEVAL_POINTERS from VCN zero. Reject a partial list.
        ok = control(file, 0x90073, c.byref(start), 8, extents, c.sizeof(extents),
                     c.byref(length), None)
        if not ok and c.get_last_error() == 38:  # ERROR_HANDLE_EOF at VCN 0
            return 0
        require(ok)
        count = extents[0] & 0xFFFFFFFF
        if not count or length.value != 16 + 16 * count or extents[1] != 0:
            raise OSError("unexpected extent header")
        for i in range(count):
            if extents[3+2*i] < 0 or extents[2+2*i] <= extents[1 if not i else 2*i]:
                raise OSError("sparse or disordered extent")
        return extents[2*count]
    finally:
        require(close_file(file))


class Disks:
    """Raw totals for the whole disk and the volume. Never summed together."""
    def __init__(self, path, instance):
        volume = Path(path).resolve().drive
        if volume not in instance.split() or not instance.split()[0].isdigit():
            raise ValueError("specify the actual PhysicalDisk instance including the measured volume")
        self.paths = {}
        self.counters = {}
        self.q = handle()
        check(query(None, 0, c.byref(self.q)))
        try:
            for label, source in [("disk", f"PhysicalDisk({instance})"),
                                  ("volume", f"LogicalDisk({volume})")]:
                for field, name in [("bytes", "Disk Write Bytes/sec"), ("calls", "Disk Writes/sec"),
                                    ("read", "Disk Read Bytes/sec"), ("reads", "Disk Reads/sec")]:
                    key = f"{label}_{field}"
                    path = f"\\{source}\\{name}"
                    h = handle()
                    check(counter(self.q, path, 0, c.byref(h)))
                    self.paths[key] = path
                    self.counters[key] = h
            self.snapshot()
        except BaseException:
            self.close()
            raise

    def close(self):
        check(close(self.q))

    def snapshot(self):
        check(sample(self.q))
        data = {"elapsed_ns": time.perf_counter_ns()}
        idle, system, user = u64(), u64(), u64()
        require(times(c.byref(idle), c.byref(system), c.byref(user)))
        data.update(cpu_idle=idle.value, cpu_total=system.value + user.value)
        for key, h in self.counters.items():
            value = Raw()
            check(raw(h, None, c.byref(value)))
            if value.status not in (0, 1):
                check(value.status)
            data[key] = value.first
        return data


def difference(start, end):
    d = {k: end[k] - v for k, v in start.items()}
    for k in d:
        if d[k] < 0:
            raise ValueError(f"{k} reset or rolled over")
    return d


class Ntfs:
    """Read-only FSCTL_FILESYSTEM_GET_STATISTICS_EX from the volume root.

    FILESYSTEM_STATISTICS_EX is 104 bytes. The following NTFS_STATISTICS_EX
    fields have their native winioctl.h offsets. Do not add these to
    PDH. In particular LogFileWriteBytes is not covered by MetaDataWriteBytes
    on the measured host. Reject unknown versions and truncated strides.
    """
    offsets = dict(user_ops=32, user_bytes=40, user_disk=48,
                   meta_ops=80, meta_bytes=88, meta_disk=96,
                   mft_bytes=104+32, mirror_bytes=104+80,
                   root_bytes=104+144, bitmap_bytes=104+176,
                   mft_bitmap_bytes=104+240, index_bytes=104+304, log_bytes=104+336)

    def __init__(self, path):
        self.root = open_file(str(Path(path).resolve().anchor), 0, 7, None, 3, 0x02000000, None)
        if self.root == handle(-1).value:
            raise c.WinError(c.get_last_error())
        self.buf = c.create_string_buffer(1024*1024)

    def close(self):
        require(close_file(self.root))

    def snapshot(self):
        import struct
        size = word()
        require(control(self.root, 0x9038c, None, 0, self.buf, len(self.buf), c.byref(size), None))
        pos = 0
        data = {"ntfs_" + key: 0 for key in self.offsets}
        while pos < size.value:
            kind, version, stride = struct.unpack_from("<HHI", self.buf, pos)
            if (kind, version) != (1, 1) or stride < 448 or stride % 64 or pos+stride > size.value:
                raise ValueError("unexpected NTFS statistics layout")
            for key, offset in self.offsets.items():
                data["ntfs_" + key] += struct.unpack_from("<Q", self.buf, pos + offset)[0]
            pos += stride
        if not pos:
            raise ValueError("empty NTFS counters")
        return data


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("instance")
    parser.add_argument("file", type=Path)
    args = parser.parse_args()
    print(cluster_size(args.file), allocation(args.file))
    disk = Disks(args.file, args.instance)
    try:
        x = disk.snapshot()
        print(x)
        time.sleep(3)
        print(difference(x, disk.snapshot()))
    finally:
        disk.close()
