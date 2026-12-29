//! Small safe boundary for two read-only Windows shell queries.
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
    Shell::{QUNS_ACCEPTS_NOTIFICATIONS, SHQueryUserNotificationState},
};

pub fn can_notify() -> bool {
    let mut state = 0;
    // SAFETY: the OS writes a single integer to a valid local output.
    unsafe { SHQueryUserNotificationState(&mut state) >= 0 && state == QUNS_ACCEPTS_NOTIFICATIONS }
}
pub fn last_input() -> Option<u32> {
    let mut state = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: correct size, writable struct and no retained pointers.
    (unsafe { GetLastInputInfo(&mut state) } != 0).then_some(state.dwTime)
}

pub mod video;
