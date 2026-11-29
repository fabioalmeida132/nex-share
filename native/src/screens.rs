//! Screens that can be captured.

use serde::Serialize;

#[derive(Serialize, Clone, Debug)]
pub struct Screen {
    /// Windows: DXGI output index on the default adapter, the same index FFmpeg's ddagrab uses.
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[cfg(windows)]
pub fn list() -> Result<Vec<Screen>, String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    // ddagrab captures outputs of the default adapter (index 0) only.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(|e| e.to_string())?;
    let adapter = unsafe { factory.EnumAdapters1(0) }.map_err(|e| format!("Placa de vídeo não encontrada: {e}"))?;
    let mut screens = Vec::new();
    let mut index = 0;
    while let Ok(output) = unsafe { adapter.EnumOutputs(index) } {
        if let Ok(desc) = unsafe { output.GetDesc() } {
            let r = desc.DesktopCoordinates;
            screens.push(Screen {
                index,
                name: format!("Monitor {}", index + 1),
                width: (r.right - r.left).max(0) as u32,
                height: (r.bottom - r.top).max(0) as u32,
                primary: r.left == 0 && r.top == 0,
            });
        }
        index += 1;
    }
    if screens.is_empty() {
        return Err("Nenhum monitor ligado à placa de vídeo principal foi encontrado.".into());
    }
    Ok(screens)
}

/// Linux (X11): FFmpeg's x11grab captures the whole X screen.
#[cfg(not(windows))]
pub fn list() -> Result<Vec<Screen>, String> {
    Ok(vec![Screen { index: 0, name: "Tela inteira".into(), width: 0, height: 0, primary: true }])
}

/// An application window that can be captured on its own (Windows Graphics Capture).
#[derive(Serialize, Clone, Debug)]
pub struct AppWindow {
    /// The window handle (HWND), passed to FFmpeg's gfxcapture.
    pub id: u64,
    pub title: String,
    /// Executable name, e.g. "cs2.exe".
    pub exe: String,
    pub width: u32,
    pub height: u32,
}

/// Top-level windows a person would recognise in the taskbar: visible, titled, not minimised
/// (Windows can't capture minimised windows), not tool/hidden (cloaked) ones, not TelaShare.
#[cfg(windows)]
pub fn windows() -> Result<Vec<AppWindow>, String> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindow, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
    };

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<HWND>);
        list.push(hwnd);
        true.into()
    }

    let mut handles: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize)) }.map_err(|e| e.to_string())?;

    let own_pid = unsafe { GetCurrentProcessId() };
    let mut out = Vec::new();
    for hwnd in handles {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                continue;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
                continue;
            }
            if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if cloaked != 0 {
                continue;
            }
            let mut title = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut title);
            if len <= 0 {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == own_pid {
                continue;
            }
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let (width, height) = ((rect.right - rect.left).max(0) as u32, (rect.bottom - rect.top).max(0) as u32);
            if width < 32 || height < 32 {
                continue;
            }
            let mut exe = String::new();
            if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut buf = [0u16; 1024];
                let mut size = buf.len() as u32;
                let name = windows::core::PWSTR(buf.as_mut_ptr());
                if QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, name, &mut size).is_ok() {
                    let path = String::from_utf16_lossy(&buf[..size as usize]);
                    exe = path.rsplit('\\').next().unwrap_or_default().to_string();
                }
                let _ = CloseHandle(process);
            }
            out.push(AppWindow {
                id: hwnd.0 as usize as u64,
                title: String::from_utf16_lossy(&title[..len as usize]),
                exe,
                width,
                height,
            });
        }
    }
    Ok(out)
}

/// Linux: window capture isn't supported (x11grab captures the whole screen).
#[cfg(not(windows))]
pub fn windows() -> Result<Vec<AppWindow>, String> {
    Ok(Vec::new())
}
