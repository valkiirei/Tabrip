//! Windows features outside the window: keys that work everywhere, copied links, drops, sound and autostart.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32};

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Event {
    Hotkey,
    /// The keys could not be used, because another program has them.
    HotkeyTaken,
    Copied(String),
    /// The user started the app a second time.
    Show,
    /// The setup program wants to replace or remove the app.
    Quit,
}

#[derive(Default)]
pub struct Options {
    pub hotkey: AtomicI32,
    pub offers: AtomicBool,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Drop {
    Over(bool),
    Link(String),
    File(PathBuf),
}

#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn first_instance(_wait: bool) -> bool {
        true
    }
    pub fn release_instance() {}
    pub fn listen(_options: std::sync::Arc<Options>, _event: impl Fn(Event) + Send + 'static) {}
    pub fn autostart(_on: bool) {}
    pub fn play(_wav: Option<&Path>) {}
}
#[cfg(not(windows))]
pub use other::*;

#[cfg(windows)]
mod win {
    use super::*;
    use crate::tools;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
    use std::time::Duration;
    use windows::Win32::Foundation::*;
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    use windows::Win32::System::Com::*;
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::*;
    use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::{PCWSTR, Ref, implement, w};

    static INSTANCE: AtomicIsize = AtomicIsize::new(0);

    /// False when tabrip runs already. That copy then shows its window.
    /// `wait` is for a start directly after an update, when the old copy is still closing.
    pub fn first_instance(wait: bool) -> bool {
        for round in 0..20 {
            unsafe {
                let Ok(event) = CreateEventW(None, false, false, w!("Local\\tabrip-show")) else { return true };
                if GetLastError() != ERROR_ALREADY_EXISTS {
                    INSTANCE.store(event.0 as isize, Relaxed);
                    return true;
                }
                if !wait || round == 19 {
                    let _ = SetEvent(event);
                    return false;
                }
                let _ = CloseHandle(event);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        false
    }

    pub fn release_instance() {
        let event = INSTANCE.swap(0, Relaxed);
        if event != 0 {
            let _ = unsafe { CloseHandle(HANDLE(event as _)) };
        }
    }

    fn set_hotkey(choice: i32) -> bool {
        let (mods, key) = match choice {
            1 => (MOD_CONTROL | MOD_ALT, VK_D),
            2 => (MOD_ALT | MOD_SHIFT, VK_D),
            3 => (MOD_CONTROL, VK_F9),
            _ => return true,
        };
        unsafe { RegisterHotKey(None, 1, mods | MOD_NOREPEAT, key.0 as u32).is_ok() }
    }

    pub fn listen(options: Arc<Options>, event: impl Fn(Event) + Send + 'static) {
        std::thread::spawn(move || unsafe {
            let mut hotkey = 0;
            let mut copied = GetClipboardSequenceNumber();
            SetTimer(None, 0, 400, None);
            // installer/tabrip.nsi uses the same name.
            let quit = CreateEventW(None, false, false, w!("Local\\tabrip-quit")).unwrap_or_default();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                if m.message == WM_HOTKEY {
                    event(Event::Hotkey);
                }
                if m.message != WM_TIMER {
                    continue;
                }
                let wanted = options.hotkey.load(Relaxed);
                if wanted != hotkey {
                    let _ = UnregisterHotKey(None, 1);
                    hotkey = wanted;
                    if !set_hotkey(wanted) {
                        event(Event::HotkeyTaken);
                    }
                }
                let now = GetClipboardSequenceNumber();
                if now != copied {
                    copied = now;
                    if let Some(text) = options.offers.load(Relaxed).then(clipboard).flatten() {
                        event(Event::Copied(text));
                    }
                }
                let show = INSTANCE.load(Relaxed);
                if show != 0 && WaitForSingleObject(HANDLE(show as _), 0) == WAIT_OBJECT_0 {
                    event(Event::Show);
                }
                if !quit.is_invalid() && WaitForSingleObject(quit, 0) == WAIT_OBJECT_0 {
                    event(Event::Quit);
                }
            }
        });
    }

    /// Copied text, but only when it is short enough to be a link.
    fn clipboard() -> Option<String> {
        unsafe {
            OpenClipboard(None).ok()?;
            let text = GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| text(HGLOBAL(h.0), 2000));
            let _ = CloseClipboard();
            text
        }
    }

    unsafe fn text(memory: HGLOBAL, limit: usize) -> Option<String> {
        unsafe {
            let count = GlobalSize(memory) / 2;
            if count > limit {
                return None;
            }
            let start = GlobalLock(memory) as *const u16;
            if start.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(start, count);
            let end = units.iter().position(|u| *u == 0).unwrap_or(count);
            let text = String::from_utf16_lossy(&units[..end]);
            let _ = GlobalUnlock(memory);
            Some(text)
        }
    }

    pub fn autostart(on: bool) {
        const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let mut c = tools::command("reg.exe");
        match std::env::current_exe() {
            Ok(exe) if on => c.args(["add", KEY, "/v", "tabrip", "/t", "REG_SZ", "/f", "/d"]).arg(format!("\"{}\" --tray", exe.display())),
            _ => c.args(["delete", KEY, "/v", "tabrip", "/f"]),
        };
        let _ = c.spawn();
    }

    /// Plays a WAV file. None stops the sound.
    pub fn play(wav: Option<&Path>) {
        unsafe {
            match wav {
                Some(f) => {
                    let name: Vec<u16> = f.as_os_str().encode_wide().chain([0]).collect();
                    let _ = PlaySoundW(PCWSTR(name.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
                }
                None => { let _ = PlaySoundW(PCWSTR::null(), None, Default::default()); }
            }
        }
    }

    #[implement(IDropTarget)]
    struct Target {
        send: Box<dyn Fn(Drop)>,
    }

    fn wanted(format: u16) -> FORMATETC {
        FORMATETC { cfFormat: format, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
    }

    fn dropped(data: &IDataObject) -> Option<Drop> {
        unsafe {
            if let Ok(mut medium) = data.GetData(&wanted(CF_HDROP.0)) {
                let mut name = [0u16; 1024];
                let length = DragQueryFileW(HDROP(medium.u.hGlobal.0), 0, Some(&mut name));
                ReleaseStgMedium(&mut medium);
                return Some(Drop::File(String::from_utf16_lossy(&name[..length as usize]).into()));
            }
            let mut medium = data.GetData(&wanted(CF_UNICODETEXT.0)).ok()?;
            let text = text(medium.u.hGlobal, 100_000);
            ReleaseStgMedium(&mut medium);
            Some(Drop::Link(text?.lines().next()?.trim().into()))
        }
    }

    impl IDropTarget_Impl for Target_Impl {
        fn DragEnter(&self, _: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
            (self.send)(Drop::Over(true));
            self.DragOver(Default::default(), &POINTL::default(), effect)
        }
        fn DragOver(&self, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
            // Use only what the other program allows. A browser often allows only a link.
            unsafe {
                let allowed = *effect;
                *effect = if allowed.contains(DROPEFFECT_COPY) { DROPEFFECT_COPY } else { allowed & DROPEFFECT_LINK };
            }
            Ok(())
        }
        fn DragLeave(&self) -> windows::core::Result<()> {
            (self.send)(Drop::Over(false));
            Ok(())
        }
        fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, _: &POINTL, effect: *mut DROPEFFECT) -> windows::core::Result<()> {
            (self.send)(Drop::Over(false));
            if let Some(found) = data.as_ref().and_then(dropped) {
                (self.send)(found);
            }
            self.DragOver(Default::default(), &POINTL::default(), effect)
        }
    }

    /// Call on the window thread. The window library accepts only files, so this replaces its target.
    pub fn accept_drops(window: isize, send: impl Fn(Drop) + 'static) {
        unsafe {
            let window = HWND(window as _);
            let _ = RevokeDragDrop(window);
            let target: IDropTarget = Target { send: Box::new(send) }.into();
            if let Err(e) = RegisterDragDrop(window, &target) {
                eprintln!("Drops do not work: {e}");
            }
        }
    }
}
#[cfg(windows)]
pub use win::*;
