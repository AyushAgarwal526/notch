//! Choices from the right-click menu, kept in the registry.

use windows::Win32::System::Registry::*;
use windows_core::{HSTRING, PCWSTR, w};

const KEY: PCWSTR = w!("Software\\Notch");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("Notch");

pub struct Settings {
    /// Stays at the medium size instead of shrinking to the tab.
    pub pinned: bool,
    pub draggable: bool,
    pub enabled: bool,
    /// The slider sets the playing app's own volume instead of the whole system's.
    pub app_volume: bool,
    /// The volume keys show the level in the notch instead of in Windows' pop-up.
    pub volume_keys: bool,
    /// On battery, the bars and the colour stand still.
    pub save_power: bool,
    /// Distance from the middle of the screen, in 1/10000 of its width.
    pub place: i32,
}

impl Settings {
    pub fn load() -> Self {
        Self {
            pinned: read(KEY, w!("Pinned"), 0) != 0,
            draggable: read(KEY, w!("Draggable"), 0) != 0,
            enabled: read(KEY, w!("Enabled"), 1) != 0,
            app_volume: read(KEY, w!("AppVolume"), 0) != 0,
            volume_keys: read(KEY, w!("VolumeKeys"), 1) != 0,
            save_power: read(KEY, w!("SavePower"), 1) != 0,
            place: (read(KEY, w!("Place"), 0) as i32).clamp(-5000, 5000),
        }
    }

    pub fn save(&self) {
        write(w!("Pinned"), self.pinned as u32);
        write(w!("Draggable"), self.draggable as u32);
        write(w!("Enabled"), self.enabled as u32);
        write(w!("AppVolume"), self.app_volume as u32);
        write(w!("VolumeKeys"), self.volume_keys as u32);
        write(w!("SavePower"), self.save_power as u32);
        write(w!("Place"), self.place as u32);
    }
}

fn read(key: PCWSTR, name: PCWSTR, default: u32) -> u32 {
    let (mut value, mut size) = (default, 4);
    let out = Some(&mut value as *mut _ as _);
    unsafe {
        let _ = RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, out, Some(&mut size));
    }
    value
}

fn write(name: PCWSTR, value: u32) {
    let data = Some(&value as *const _ as _);
    let _ = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, name, REG_DWORD.0, data, 4) };
}

/// Settings > Personalisation > Colours > Transparency effects.
pub fn transparency_on() -> bool {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    read(key, w!("EnableTransparency"), 1) != 0
}

pub fn starts_with_windows() -> bool {
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None).is_ok()
    }
}

pub fn set_start_with_windows(on: bool) {
    unsafe {
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
        } else if let Ok(exe) = std::env::current_exe() {
            let value = HSTRING::from(format!("\"{}\"", exe.display()));
            let bytes = (value.len() as u32 + 1) * 2;
            let data = Some(value.as_ptr().cast());
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ.0, data, bytes);
        }
    }
}
