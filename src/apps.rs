//! Opens apps, and finds the window, and in a browser the tab, that is playing.

use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, HSTRING, PWSTR, Result, w};

/// Opens an app link or web address.
pub fn open(link: &str) {
    unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(link), None, None, SW_SHOWNORMAL) };
}

/// Brings what plays `title` to the front. `app` is the id the app gave Windows.
pub fn show(app: String, title: String) {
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
            open("spotify:"); // closed to the tray
        } else {
            open(&format!("shell:AppsFolder\\{app}"));
        }
    });
}

/// "Spotify.exe" and "Brave.Profile1" give "spotify" and "brave".
fn process_of(app: &str) -> String {
    app.split('.').next().unwrap_or_default().to_lowercase()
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
        let Some(tab) = find_tab(&ui.ControlViewWalker()?, &ui.ElementFromHandle(hwnd)?, title) else {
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
) -> Option<IUIAutomationElement> {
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
                let found = find_tab(walker, &element, title);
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
        if length > 0 && !tool && IsWindowVisible(hwnd).as_bool() && process(hwnd) == search.process {
            search.windows.push((hwnd, String::from_utf16_lossy(&text[..length])));
        }
        BOOL(1)
    }
}

/// Name of the program that owns a window, without ".exe".
unsafe fn process(hwnd: HWND) -> String {
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut id));
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else {
            return String::new();
        };
        let (mut path, mut size) = ([0; 1024], 1024);
        let found =
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut size);
        let _ = CloseHandle(handle);
        if found.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&path[..size as usize]).to_lowercase();
        let name = path.rsplit('\\').next().unwrap_or_default();
        name.trim_end_matches(".exe").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_give_process_names() {
        for (app, name) in [("Spotify.exe", "spotify"), ("Brave", "brave"), ("Chrome.UserData.P1", "chrome")] {
            assert_eq!(process_of(app), name);
        }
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
