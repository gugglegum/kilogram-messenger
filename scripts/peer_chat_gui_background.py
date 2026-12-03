"""Read-only bounded native metadata for ONE disposable GUI process.

No input, activation, titles, clipboard, foreign-window contents or OS settings.
GPU proof stays in the GUI's existing private qualification protocol.
"""
import ctypes
from ctypes import wintypes
import json
import os
import threading
import time
import tomllib
from pathlib import Path


def non_interfering_sdk_dispatcher(window):
    # Pinned winit0.30.13 create_event_target_window. Class alone is NOT enough:
    # require the actual zero-alpha, no-activate, click-through/tool styles.
    required = 0x08000000 | 0x00080000 | 0x00000020 | 0x00000080
    identified = window['window_class'] == 'Winit Thread Event Target' and window['ex_style'] & required == required
    zero_alpha = window['layered_query_succeeded'] and window['layered_flags'] & 2 == 2 and window['layered_alpha'] == 0
    # This pinned constructor leaves its LAYERED target uninitialized: it
    # neither calls SetLayeredWindowAttributes nor UpdateLayeredWindow. Windows
    # does not display such a layer. Do not generalize a failed opacity query
    # to arbitrary classes/styles/geometries or other errors (e.g. access denied).
    uninitialized = (not window['layered_query_succeeded']
                     and window.get('layered_query_error') == 0
                     and window.get('style') == 0x94000000
                     and window.get('rect') == [0, 0, 16, 16])
    return identified and (zero_alpha or uninitialized)


class BackgroundObservation:
    def __init__(self, path, deadline):
        assert os.name == 'nt', 'This qualified native metadata path is Windows-only'
        lock = tomllib.loads((Path(__file__).resolve().parents[1] / 'Cargo.lock').read_text(encoding='utf-8'))
        winit = [p for p in lock['package'] if p['name'] == 'winit']
        assert len(winit) == 1 and winit[0]['version'] == '0.30.13' and winit[0]['checksum'] == 'a6755fa58a9f8350bd1e472d4c3fcc25f824ec358933bba33306d0b63df5978d', 'Native dispatcher predicate requires the reviewed pinned backend'
        self.path, self.deadline = path, deadline
        self.u = ctypes.WinDLL('user32', use_last_error=True)
        self.u.GetForegroundWindow.restype = wintypes.HWND
        self.u.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        self.u.GetWindowThreadProcessId.restype = wintypes.DWORD
        self.u.GetWindowRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
        self.u.GetWindowRect.restype = wintypes.BOOL
        self.u.IsWindowVisible.argtypes = [wintypes.HWND]
        self.u.IsWindowVisible.restype = wintypes.BOOL
        self.u.IsIconic.argtypes = [wintypes.HWND]
        self.u.IsIconic.restype = wintypes.BOOL
        self.u.IsWindow.argtypes = [wintypes.HWND]
        self.u.IsWindow.restype = wintypes.BOOL
        self.u.GetSystemMetrics.argtypes = [ctypes.c_int]
        self.u.GetSystemMetrics.restype = ctypes.c_int
        self.u.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        self.u.GetClassNameW.restype = ctypes.c_int
        self.u.GetWindowLongPtrW.argtypes = [wintypes.HWND, ctypes.c_int]
        self.u.GetWindowLongPtrW.restype = ctypes.c_ssize_t
        self.u.GetLayeredWindowAttributes.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD), ctypes.POINTER(ctypes.c_ubyte), ctypes.POINTER(wintypes.DWORD)]
        self.u.GetLayeredWindowAttributes.restype = wintypes.BOOL
        self.dwm = ctypes.WinDLL('dwmapi', use_last_error=True)
        self.dwm.DwmGetWindowAttribute.argtypes = [wintypes.HWND, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD]
        self.dwm.DwmGetWindowAttribute.restype = ctypes.c_long
        self.callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        self.u.EnumWindows.argtypes = [self.callback_type, wintypes.LPARAM]
        self.u.EnumWindows.restype = wintypes.BOOL
        left, top, width, height = (self.u.GetSystemMetrics(n) for n in (76, 77, 78, 79))
        assert width > 0 and height > 0, 'Unknown virtual desktop bounds'
        self.desktop = [left, top, left + width, top + height]
        self.position = [min(0, left) - 8192, min(0, top) - 8192]
        assert all(-1_000_000 <= v <= -4096 for v in self.position), 'Offscreen coordinate bound'
        self.pid = None
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.states, self.problems = [], []
        self.samples, self.owned_samples, self.seen = 0, 0, set()
        self.initial_foreground, self.last_foreground = None, None
        self.foreground_changes = 0
        self.last_state = None
        self.thread = threading.Thread(target=self.sample, name='own-GUI-metadata', daemon=True)
        self.thread.start()

    def bind(self, process):
        # Retain the actual Popen process, not a replaceable name/guessed PID.
        self.process, self.pid = process, process.pid

    def foreground(self):
        window = self.u.GetForegroundWindow()
        pid = wintypes.DWORD()
        if window:
            assert self.u.GetWindowThreadProcessId(window, ctypes.byref(pid)), 'Foreground PID query failed'
        return pid.value

    def sample(self):
        try:
            while not self.stop.is_set() and time.perf_counter() < self.deadline:
                foreground = self.foreground()
                owned = []
                pid = self.pid
                if pid is not None and self.process.poll() is not None:
                    pid = None  # Do not adopt a recycled PID after this retained child exits.
                if pid is not None:
                    callback_errors = []
                    def observe(window, _):
                        try:
                            current = wintypes.DWORD()
                            if not self.u.GetWindowThreadProcessId(window, ctypes.byref(current)):
                                return True  # A non-owned window may disappear during enumeration.
                            if current.value != pid:
                                return True
                            rect = wintypes.RECT()
                            if not self.u.GetWindowRect(window, ctypes.byref(rect)):
                                if not self.u.IsWindow(window):
                                    return True  # Conclusively destroyed owned handle.
                                raise RuntimeError('Live owned window geometry query failed')
                            coordinates = [rect.left, rect.top, rect.right, rect.bottom]
                            visible = bool(self.u.IsWindowVisible(window))
                            class_buffer = ctypes.create_unicode_buffer(256)
                            class_length = self.u.GetClassNameW(window, class_buffer, len(class_buffer))
                            cloaked = wintypes.DWORD()
                            cloak_result = self.dwm.DwmGetWindowAttribute(window, 14, ctypes.byref(cloaked), ctypes.sizeof(cloaked))
                            key, alpha, flags = wintypes.DWORD(), ctypes.c_ubyte(), wintypes.DWORD()
                            ctypes.set_last_error(0)
                            layered_ok = bool(self.u.GetLayeredWindowAttributes(window, ctypes.byref(key), ctypes.byref(alpha), ctypes.byref(flags)))
                            layered_error = ctypes.get_last_error() if not layered_ok else 0
                            d = self.desktop
                            intersects = coordinates[2] > d[0] and coordinates[0] < d[2] and coordinates[3] > d[1] and coordinates[1] < d[3]
                            owned.append(dict(hwnd=int(window), rect=coordinates, visible=visible, iconic=bool(self.u.IsIconic(window)), intersects_desktop=intersects,
                                              window_class=class_buffer.value if class_length else None,
                                              style=int(self.u.GetWindowLongPtrW(window, -16)) & 0xFFFFFFFF,
                                              ex_style=int(self.u.GetWindowLongPtrW(window, -20)) & 0xFFFFFFFF,
                                              DWM_cloaked=int(cloaked.value) if cloak_result == 0 else None, DWM_query_result=int(cloak_result),
                                              layered_query_succeeded=layered_ok, layered_alpha=int(alpha.value) if layered_ok else None,
                                              layered_flags=int(flags.value) if layered_ok else 0, layered_query_error=layered_error))
                            owned[-1]['non_interfering_sdk_dispatcher'] = non_interfering_sdk_dispatcher(owned[-1])
                            return True
                        except Exception as e:
                            callback_errors.append(repr(e))
                            return False
                    assert self.u.EnumWindows(self.callback_type(observe), 0), 'Owned window enumeration failed'
                    assert not callback_errors, callback_errors
                with self.lock:
                    self.samples += 1
                    if self.initial_foreground is None:
                        self.initial_foreground = foreground
                    elif self.last_foreground != foreground:
                        self.foreground_changes += 1
                    self.last_foreground = foreground
                    if pid is not None:
                        self.owned_samples += 1
                        if foreground == pid:
                            if len(self.problems) < 16:self.problems.append(dict(kind='owned-foreground', tick=time.perf_counter()))
                            self.stop.set()
                    for w in owned:
                        self.seen.add(w['hwnd'])
                        if w['visible'] and w['intersects_desktop'] and not w['non_interfering_sdk_dispatcher']:
                            if len(self.problems) < 16:self.problems.append(dict(kind='owned-visible-on-desktop', window=w, tick=time.perf_counter()))
                            self.stop.set()
                    if owned != self.last_state:
                        assert len(self.states) < 4096 and len(self.problems) < 16, 'Native observation output bound'
                        self.states.append(dict(tick=time.perf_counter(), windows=owned))
                        self.last_state = owned
                self.stop.wait(.025)
            if not self.stop.is_set():
                raise TimeoutError('Native observation deadline exhausted before completion')
        except Exception as e:
            with self.lock:
                if len(self.problems) < 16:self.problems.append(dict(kind='query-error', error=repr(e)))

    def finish(self):
        self.stop.set()
        self.thread.join(2)
        with self.lock:
            exited = self.pid is not None and self.process.poll() is not None
            passed = not self.thread.is_alive() and not self.problems and bool(self.seen) and self.owned_samples >= 2 and exited
            result = dict(passed=passed, pid=self.pid, virtual_desktop=self.desktop, requested_offscreen_position=self.position,
                          samples=self.samples, owned_samples=self.owned_samples, observed_own_window_handles=sorted(self.seen),
                          first_foreground_pid=self.initial_foreground, last_foreground_pid=self.last_foreground,
                          foreground_changes=self.foreground_changes, problems=self.problems, own_window_transitions=self.states,
                          metadata_only=True, global_input_or_activation_or_clipboard_calls=False,
                          process_exited=exited, sampling_ms=25, no_claim_of_exhaustive_unsampled_OS_events=True)
            result['pinned_winit_version'] = '0.30.13'
            result['SDK_target_visibility_basis'] = 'Zero-alpha attributes OR exact source-bound uninitialized layered dispatcher; WS_VISIBLE alone is not pixel visibility. No unknown class/error is exempted.'
        self.path.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
        return result

    def check(self):
        with self.lock:
            assert not self.problems, 'Background native observation failed: ' + repr(self.problems[:2])

    def checkpoint(self):
        with self.lock:
            value = dict(final=False, pid=self.pid, samples=self.samples, owned_samples=self.owned_samples,
                         problems=list(self.problems), own_window_transitions=list(self.states),
                         virtual_desktop=self.desktop, metadata_only=True)
        self.path.with_suffix('.checkpoint.json').write_text(json.dumps(value, indent=2) + '\n', encoding='utf-8')
