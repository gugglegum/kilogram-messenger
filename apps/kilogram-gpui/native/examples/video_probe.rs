//! Offline smoke probe. Pass a local silent MP4 to exercise the stream
//! adapter, decoder, media clock and seeking on a hidden child window.
use kilogram_native::video::Player;
use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use std::time::{Duration, Instant};
use windows::{
    Win32::{Foundation::HWND, System::Com::*, UI::WindowsAndMessaging::*},
    core::w,
};

struct Parent(HWND);
impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = Win32WindowHandle::new((self.0.0 as isize).try_into().unwrap());
        // SAFETY: parent outlives the borrowed handle and player.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(std::env::args_os().nth(1).ok_or("expected test MP4")?)?;
    let len = bytes.len() as u64;
    let (width, height, frame) =
        kilogram_native::video::poster(std::io::Cursor::new(bytes.clone()), len)?;
    assert_eq!(frame.len(), width as usize * height as usize * 3);
    assert!(frame.windows(2).any(|p| p[0] != p[1]));
    println!("video poster {width} x {height}");
    // SAFETY: apartment, invisible window and message queue on this thread only.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let root = Parent(CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            400,
            300,
            None,
            None,
            None,
            None,
        )?);
        let mut player = Player::open(&root, std::io::Cursor::new(bytes), len)?;
        let started = Instant::now();
        let mut seek = false;
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some((at, total, playing)) = player.frame(400, 300, 50) {
                if !seek && playing && at > 60 && total >= 1800 {
                    println!("running at {at} of {total} ms");
                    player.seek(1400);
                    seek = true;
                } else if seek && playing && at >= 1400 {
                    println!("playback at {at} ms after seek");
                    break;
                }
            }
            if started.elapsed() > Duration::from_secs(8) {
                return Err("decoder timeout".into());
            }
            std::thread::sleep(Duration::from_millis(12));
        }
        drop(player);
        DestroyWindow(root.0)?;
        CoUninitialize();
    }
    Ok(())
}
