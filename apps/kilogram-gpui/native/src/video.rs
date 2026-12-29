//! The decoder sees a seekable read-only stream, never a URL or a file name.
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ffi::c_void,
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
};
use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, E_FAIL, E_NOTIMPL, E_POINTER, HWND, S_FALSE, S_OK},
        Media::MediaFoundation::*,
        System::Com::*,
        UI::WindowsAndMessaging::*,
    },
    core::{HRESULT, Ref, Result, implement, w},
};

pub trait Reader: Read + Seek + Send + 'static {}
impl<T: Read + Seek + Send + 'static> Reader for T {}

#[implement(IStream)]
struct Source {
    bytes: Mutex<Box<dyn Reader>>,
    len: u64,
}

impl ISequentialStream_Impl for Source_Impl {
    fn Read(&self, buf: *mut c_void, count: u32, read: *mut u32) -> HRESULT {
        // SAFETY: ISequentialStream supplies a writable destination of cb bytes
        // and optionally an output DWORD, valid until the method returns.
        if !read.is_null() {
            unsafe { read.write(0) }
        }
        if count == 0 {
            return S_OK;
        }
        if buf.is_null() {
            return E_POINTER;
        }
        let Ok(mut source) = self.bytes.lock() else {
            return E_FAIL;
        };
        let mut temp = [0u8; 16384];
        let mut done = 0usize;
        while done < count as usize {
            let size = temp.len().min(count as usize - done);
            let Ok(n) = source.read(&mut temp[..size]) else {
                return E_FAIL;
            };
            if n == 0 {
                break;
            }
            if n > size {
                return E_FAIL;
            }
            unsafe { std::ptr::copy_nonoverlapping(temp.as_ptr(), buf.cast::<u8>().add(done), n) }
            done += n;
        }
        if !read.is_null() {
            unsafe { read.write(done as u32) }
        }
        if done == count as usize {
            S_OK
        } else {
            S_FALSE
        }
    }
    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        E_ACCESSDENIED
    }
}

// Extract the first decoded frame with the same read-only stream as playback.
// Conversion to a compact JPEG for the chat happens outside the Windows ABI.
pub fn poster(bytes: impl Reader, len: u64) -> Result<(u32, u32, Vec<u8>)> {
    struct Runtime;
    impl Drop for Runtime {
        fn drop(&mut self) {
            // SAFETY: balance this thread's successful initialization.
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
        }
    }
    // SAFETY: called on a dedicated background thread. Output values stay
    // alive throughout synchronous MF calls. The decoder owns the stream.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            CoUninitialize();
            return Err(e);
        }
        let _runtime = Runtime;
        let stream: IStream = Source {
            bytes: Mutex::new(Box::new(bytes)),
            len,
        }
        .into();
        let data = MFCreateMFByteStreamOnStream(&stream)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let settings = attrs.ok_or(E_FAIL)?;
        settings.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromByteStream(&data, &settings)?;
        let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let dimensions = |format: &IMFMediaType| -> Result<(u32, u32)> {
            let size = format.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            if w == 0 || h == 0 || w > 4096 || h > 4096 || w * h > 9_000_000 {
                return Err(E_FAIL.into());
            }
            Ok((w, h))
        };
        dimensions(&reader.GetNativeMediaType(video, 0)?)?;
        let format = MFCreateMediaType()?;
        format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(video, None, &format)?;
        for _ in 0..4 {
            let mut sample = None;
            let mut flags = 0;
            reader.ReadSample(video, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            let Some(frame) = sample else { continue };
            let format = reader.GetCurrentMediaType(video)?;
            let (w, h) = dimensions(&format)?;
            if format.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_RGB32 {
                return Err(E_FAIL.into());
            }
            let stride = format.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w * 4) as i32;
            let pitch = stride.unsigned_abs() as usize;
            if pitch < (w * 4) as usize || pitch > 32768 {
                return Err(E_FAIL.into());
            }
            let buffer = frame.ConvertToContiguousBuffer()?;
            let mut rgb = vec![0u8; (w * h * 3) as usize];
            let mut ptr = std::ptr::null_mut();
            let mut used = 0;
            buffer.Lock(&mut ptr, None, Some(&mut used))?;
            let valid = !ptr.is_null() && (used as usize) >= pitch * h as usize;
            if valid {
                // SAFETY: pointer valid until Unlock, every row fits the
                // reported current buffer length, pitch and height bounded.
                let pixels = std::slice::from_raw_parts(ptr, pitch * h as usize);
                for (y, line) in rgb.chunks_exact_mut(w as usize * 3).enumerate() {
                    let row = if stride < 0 { h as usize - 1 - y } else { y };
                    for (dst, src) in line
                        .chunks_exact_mut(3)
                        .zip(pixels[row * pitch..].chunks_exact(4))
                    {
                        dst.copy_from_slice(&[src[2], src[1], src[0]]);
                    }
                }
            }
            buffer.Unlock()?;
            if !valid {
                return Err(E_FAIL.into());
            }
            return Ok((w, h, rgb));
        }
        Err(E_FAIL.into())
    }
}

impl IStream_Impl for Source_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, out: *mut u64) -> Result<()> {
        let mode = match origin {
            STREAM_SEEK_SET if offset >= 0 => SeekFrom::Start(offset as u64),
            STREAM_SEEK_CUR => SeekFrom::Current(offset),
            STREAM_SEEK_END => SeekFrom::End(offset),
            _ => return Err(E_FAIL.into()),
        };
        let pos = self
            .bytes
            .lock()
            .map_err(|_| E_FAIL)?
            .seek(mode)
            .map_err(|_| E_FAIL)?;
        // SAFETY: optional position output belongs to the calling COM client.
        if !out.is_null() {
            unsafe { out.write(pos) }
        }
        Ok(())
    }
    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM hands us storage for one STATSTG. No allocated name.
        unsafe {
            out.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.len,
                ..Default::default()
            })
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_ACCESSDENIED.into())
    }
    fn CopyTo(&self, _: Ref<'_, IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

struct Surface(HWND);
impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: created on and owned by this UI thread. The OS may have
        // already removed the child with its parent during native shutdown.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub struct Player {
    inner: IMFPMediaPlayer,
    surface: Surface,
    initial: bool,
    size: (i32, i32, i32),
}

impl Player {
    pub fn open(parent: &impl HasWindowHandle, bytes: impl Reader, len: u64) -> Result<Self> {
        let RawWindowHandle::Win32(h) = parent.window_handle().map_err(|_| E_FAIL)?.as_raw() else {
            return Err(E_FAIL.into());
        };
        let stream: IStream = Source {
            bytes: Mutex::new(Box::new(bytes)),
            len,
        }
        .into();
        // SAFETY: caller provides a live host for the duration of this call.
        // COM retains the stream until Shutdown. No async output pointers.
        unsafe {
            let surface = Surface(CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(HWND(h.hwnd.get() as _)),
                None,
                None,
                None,
            )?);
            let mut player = None;
            MFPCreateMediaPlayer(
                None,
                false,
                MFP_OPTION_NONE,
                None,
                Some(surface.0),
                Some(&mut player),
            )?;
            let result = Player {
                inner: player.ok_or(E_FAIL)?,
                surface,
                initial: true,
                size: (0, 0, 0),
            };
            let byte_stream = MFCreateMFByteStreamOnStream(&stream)?;
            let mut item = None;
            result
                .inner
                .CreateMediaItemFromObject(&byte_stream, true, 0, Some(&mut item))?;
            result.inner.SetMediaItem(&item.ok_or(E_FAIL)?)?;
            Ok(result)
        }
    }

    pub fn frame(&mut self, width: i32, height: i32, inset: i32) -> Option<(u64, u64, bool)> {
        // SAFETY: all references are local. Only the owning window drives playback.
        unsafe {
            if self.size != (width, height, inset) {
                self.size = (width, height, inset);
                let _ = MoveWindow(
                    self.surface.0,
                    0,
                    inset,
                    width,
                    (height - 2 * inset).max(1),
                    true,
                );
                let _ = self.inner.UpdateVideo();
            }
            if self.initial && self.inner.GetMediaItem().is_ok() {
                self.inner.Play().ok()?;
                self.initial = false;
            }
            let now = self.inner.GetPosition(&MFP_POSITIONTYPE_100NS).ok()?;
            let len = self.inner.GetDuration(&MFP_POSITIONTYPE_100NS).ok()?;
            let ms = |v: &StructuredStorage::PROPVARIANT| {
                i64::try_from(v).ok().map(|n| n.max(0) as u64 / 10000)
            };
            Some((
                ms(&now)?,
                ms(&len)?,
                self.inner.GetState().ok()? == MFP_MEDIAPLAYER_STATE_PLAYING,
            ))
        }
    }
    pub fn toggle(&self) {
        // SAFETY: the player is live until this wrapper is dropped.
        unsafe {
            let _ = if self.inner.GetState().ok() == Some(MFP_MEDIAPLAYER_STATE_PLAYING) {
                self.inner.Pause()
            } else {
                self.inner.Play()
            };
        }
    }
    pub fn seek(&self, ms: u64) {
        // SAFETY: a numeric variant is kept alive across the synchronous call.
        unsafe {
            let _ = self.inner.SetPosition(
                &MFP_POSITIONTYPE_100NS,
                &StructuredStorage::PROPVARIANT::from((ms as i64).saturating_mul(10000)),
            );
        }
    }
    pub fn mute(&self, mute: bool) {
        // SAFETY: COM reference is owned by self.
        unsafe {
            let _ = self.inner.SetMute(mute);
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: shutdown precedes release of the child surface.
        unsafe {
            let _ = self.inner.Shutdown();
        }
    }
}
