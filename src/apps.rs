//! Opens apps, reads their icons, and finds the window, and in a browser the tab, that is playing.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Shell::{ExtractIconExW, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, HSTRING, Interface, PWSTR, Result, w};

/// Opens an app link or web address. Starting an app can take a while, so not on the caller's time.
pub fn open(link: &'static str) {
    std::thread::spawn(move || launch(link));
}

fn launch(link: &str) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); // the shell asks for this kind
        ShellExecuteW(None, w!("open"), &HSTRING::from(link), None, None, SW_SHOWNORMAL);
    }
}

/// Whether this is the id of an installed Store app, and nothing that the shell could take for
/// another place. The id comes from the playing app, which should not get to choose what we open.
fn is_store_app(app: &str) -> bool {
    app.contains('!') && app.chars().all(|c| c.is_ascii_alphanumeric() || "._-!".contains(c))
}

/// Brings what plays `title` to the front. `app` is the id the app gave Windows.
pub fn show(app: String, title: String) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::Relaxed) {
        return; // still at the last click
    }
    // Looking through a browser's tabs has to wait for the browser, and the notch should not.
    std::thread::spawn(move || {
        let process = process_of(&app);
        if let Some(hwnd) = find(&process, &title) {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        } else if process == "spotify" {
            launch("spotify:"); // closed to the tray
        } else if is_store_app(&app) {
            launch(&format!("shell:AppsFolder\\{app}"));
        }
        BUSY.store(false, Ordering::Relaxed);
    });
}

/// "Spotify.exe" and "Brave.Profile1" give "spotify" and "brave". Some ids are a whole path.
pub fn process_of(app: &str) -> String {
    let name = app.rsplit('\\').next().unwrap_or_default();
    name.split('.').next().unwrap_or_default().to_lowercase()
}

/// Side of an app icon, in pixels.
pub const ICON: u32 = 32;

/// The icon of a running app, as premultiplied BGRA.
pub fn icon(app: &str) -> Option<Vec<u8>> {
    let name = process_of(app);
    let (mut ids, mut bytes) = (vec![0u32; 4096], 0);
    unsafe {
        EnumProcesses(ids.as_mut_ptr(), 4 * ids.len() as u32, &mut bytes).ok()?;
        let mut paths = ids[..bytes as usize / 4].iter().filter_map(|id| program(*id));
        let path = paths.find(|path| name_of(path) == name)?;
        let mut icon = HICON::default();
        ExtractIconExW(&HSTRING::from(path), 0, Some(&mut icon), None, 1);
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let pixels = wic.CreateBitmapFromHICON(icon).and_then(|b| crate::media::square(&wic, &b.cast()?, ICON));
        let _ = DestroyIcon(icon);
        pixels.ok()
    }
}

/// The window playing `title`, with its tab selected. Failing that, the app's topmost window.
fn find(process: &str, title: &str) -> Option<HWND> {
    let mut search = Search { process, windows: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut _ as isize));
        let windows = search.windows;
        // A browser window is named after its open tab.
        let named = |(_, text): &&(HWND, String)| text.contains(title);
        if title.is_empty() || windows.is_empty() {
            return windows.first().map(|w| w.0);
        }
        if let Some((hwnd, _)) = windows.iter().find(named) {
            return Some(*hwnd);
        }
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let tab = windows.iter().find(|(hwnd, _)| select_tab(*hwnd, title).unwrap_or(false));
        tab.or(windows.first()).map(|w| w.0)
    }
}

/// Switches a window to its tab whose name contains `title`. Returns false if it has none.
unsafe fn select_tab(hwnd: HWND, title: &str) -> Result<bool> {
    unsafe {
        let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let Some(tab) = find_tab(&ui.ControlViewWalker()?, &ui.ElementFromHandle(hwnd)?, title, 0) else {
            return Ok(false);
        };
        tab.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)?.Select()?;
        Ok(true)
    }
}

unsafe fn find_tab(
    walker: &IUIAutomationTreeWalker,
    parent: &IUIAutomationElement,
    title: &str,
    depth: u32,
) -> Option<IUIAutomationElement> {
    if depth > 24 {
        return None; // tabs are about 7 levels down
    }
    unsafe {
        let mut next = walker.GetFirstChildElement(parent).ok();
        while let Some(element) = next {
            let kind = element.CurrentControlType().unwrap_or_default();
            if kind == UIA_TabItemControlTypeId {
                if element.CurrentName().is_ok_and(|name| String::from_utf16_lossy(&name).contains(title)) {
                    return Some(element);
                }
            } else if kind != UIA_DocumentControlTypeId {
                // Web pages are skipped: they are huge, and reading one slows the browser down.
                let found = find_tab(walker, &element, title, depth + 1);
                if found.is_some() {
                    return found;
                }
            }
            next = walker.GetNextSiblingElement(&element).ok();
        }
        None
    }
}

struct Search<'a> {
    process: &'a str,
    /// The app's windows with their names, topmost first.
    windows: Vec<(HWND, String)>,
}

extern "system" fn visit(hwnd: HWND, search: LPARAM) -> BOOL {
    unsafe {
        let search = &mut *(search.0 as *mut Search);
        let mut text = [0; 512];
        let length = GetWindowTextW(hwnd, &mut text) as usize;
        let tool = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        if length > 0 && !tool && IsWindowVisible(hwnd).as_bool() && owner(hwnd) == search.process {
            search.windows.push((hwnd, String::from_utf16_lossy(&text[..length])));
        }
        BOOL(1)
    }
}

/// Name of the program that owns a window.
unsafe fn owner(hwnd: HWND) -> String {
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut id)) };
    process(id)
}

/// Name of a process, like "spotify".
pub fn process(id: u32) -> String {
    program(id).map_or(String::new(), |path| name_of(&path))
}

fn name_of(path: &str) -> String {
    let name = path.rsplit('\\').next().unwrap_or_default().to_lowercase();
    name.trim_end_matches(".exe").to_string()
}

/// Path of a process's program.
fn program(id: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let (mut path, mut size) = ([0; 1024], 1024);
        let found =
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut size);
        let _ = CloseHandle(handle);
        found.ok()?;
        Some(String::from_utf16_lossy(&path[..size as usize]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_give_process_names() {
        for (app, name) in [
            ("Spotify.exe", "spotify"),
            ("Brave", "brave"),
            ("Chrome.UserData.P1", "chrome"),
            (r"{1AC14E77}\App\v1.0\Player.exe", "player"),
        ] {
            assert_eq!(process_of(app), name);
        }
        assert_eq!(name_of(r"C:\Program Files\mpv\MPV.exe"), "mpv");
    }

    #[test]
    fn only_real_store_apps_are_launched() {
        assert!(is_store_app("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"));
        for bad in ["Brave", "x!..\\..\\evil.exe", "a!b/c", "a!b c", "http://x!y", ""] {
            assert!(!is_store_app(bad), "{bad}");
        }
    }

    #[test]
    fn reads_the_icon_of_a_running_program() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let pixels = icon("explorer.exe").expect("Explorer always runs");
        assert!(pixels.chunks_exact(4).any(|p| p[3] == 255) && pixels.chunks_exact(4).any(|p| p[3] == 0));
        assert!(icon("no such program").is_none());
    }

    /// Set TAB_APP and TAB_TITLE to a browser and one of its background tabs: cargo test switches -- --ignored
    #[test]
    #[ignore = "needs a running browser"]
    fn switches_to_the_playing_tab() {
        let [app, title] = ["TAB_APP", "TAB_TITLE"].map(|name| std::env::var(name).unwrap());
        let start = std::time::Instant::now();
        let hwnd = find(&app, &title).expect("a window");
        println!("found in {} ms", start.elapsed().as_millis());
        std::thread::sleep(std::time::Duration::from_millis(700));
        let mut text = [0; 512];
        let length = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
        assert!(String::from_utf16_lossy(&text[..length]).contains(&title));
    }
}
