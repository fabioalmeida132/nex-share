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
