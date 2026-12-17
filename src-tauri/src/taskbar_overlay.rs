//! Windows taskbar overlay badge: a dedicated worker thread draws a red
//! circular icon with the white total count and applies it through
//! `ITaskbarList3::SetOverlayIcon`. Other platforms get a no-op stub; the
//! module keeps Tauri types out of the worker (the window handle crosses as
//! an opaque `isize`).

use std::sync::mpsc::Sender;

/// The overlay seam the command layer talks to; tests inject a recorder.
pub(crate) trait TaskbarBadge: Send + Sync {
    fn set_badge(&self, count: u32, description: &str);
}

/// A no-op badge used off Windows and as the fallback when the window handle
/// cannot be resolved.
pub(crate) struct NoopTaskbarBadge;

impl TaskbarBadge for NoopTaskbarBadge {
    fn set_badge(&self, _count: u32, _description: &str) {}
}

#[cfg(windows)]
pub(crate) struct TaskbarWorker {
    updates: Sender<(u32, String)>,
}

#[cfg(windows)]
impl TaskbarWorker {
    pub(crate) fn spawn(hwnd: isize) -> Self {
        let (updates, receiver) = std::sync::mpsc::channel::<(u32, String)>();
        let spawned = std::thread::Builder::new()
            .name("justplan-taskbar".to_string())
            .spawn(move || platform::run_worker(hwnd, receiver));
        if let Err(error) = spawned {
            eprintln!("taskbar_overlay: could not start the badge worker: {error}");
        }
        Self { updates }
    }
}

#[cfg(windows)]
impl TaskbarBadge for TaskbarWorker {
    fn set_badge(&self, count: u32, description: &str) {
        let _ = self.updates.send((count, description.to_string()));
    }
}

#[cfg(not(windows))]
pub(crate) struct TaskbarWorker;

#[cfg(not(windows))]
impl TaskbarWorker {
    pub(crate) fn spawn(_hwnd: isize) -> Self {
        Self
    }
}

#[cfg(not(windows))]
impl TaskbarBadge for TaskbarWorker {
    fn set_badge(&self, _count: u32, _description: &str) {}
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::mpsc::Receiver;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, RECT, TRUE};
    use windows::Win32::Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC,
        CreateDIBSection, CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DEFAULT_CHARSET,
        DEFAULT_QUALITY, DeleteDC, DeleteObject, DrawTextW, Ellipse, GetStockObject, HGDIOBJ,
        NULL_PEN, OUT_DEFAULT_PRECIS, RGBQUAD, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DestroyIcon, HICON, ICONINFO, SM_CXSMICON, GetSystemMetrics,
    };

    /// The taskbar badge red (#C62828) in COLORREF 0x00BBGGRR order.
    const BADGE_RED: u32 = 0x0028_28C6;
    const BADGE_WHITE: u32 = 0x00FF_FFFF;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn icon_size(hwnd: HWND) -> i32 {
        unsafe {
            let dpi = GetDpiForWindow(hwnd);
            let scaled = if dpi > 0 {
                GetSystemMetricsForDpi(SM_CXSMICON, dpi)
            } else {
                0
            };
            let size = if scaled > 0 {
                scaled
            } else {
                GetSystemMetrics(SM_CXSMICON)
            };
            size.clamp(12, 64)
        }
    }

    /// Draws the red circular badge with white centered digits into a 32-bit
    /// DIB, builds its AND mask and wraps both into a HICON. The icon owns
    /// copies, so the temporary bitmaps are released before returning.
    pub(super) fn create_badge_icon(size: i32, count: u32) -> Result<HICON, String> {
        if size <= 0 {
            return Err("invalid icon size".to_string());
        }
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return Err("CreateCompatibleDC failed".to_string());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size,
                    biHeight: -size,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD::default()],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let color_bitmap = match CreateDIBSection(
                Some(hdc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(hdc);
                    return Err(format!("CreateDIBSection failed: {error}"));
                }
            };
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(color_bitmap.0));
                let _ = DeleteDC(hdc);
                return Err("CreateDIBSection returned no pixels".to_string());
            }
            let old_bitmap = SelectObject(hdc, HGDIOBJ(color_bitmap.0));

            let brush = CreateSolidBrush(COLORREF(BADGE_RED));
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let null_pen = GetStockObject(NULL_PEN);
            let old_pen = SelectObject(hdc, null_pen);
            let _ = Ellipse(hdc, 0, 0, size, size);
            let _ = SelectObject(hdc, old_pen);
            let _ = SelectObject(hdc, old_brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));

            let digits = count.to_string();
            let height = match digits.len() {
                1 => (size as f32 * 0.72).round() as i32,
                2 => (size as f32 * 0.56).round() as i32,
                _ => (size as f32 * 0.42).round() as i32,
            }
            .max(6);
            let face = wide("Segoe UI");
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                700,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                DEFAULT_QUALITY,
                0,
                PCWSTR(face.as_ptr()),
            );
            let old_font = if font.is_invalid() {
                HGDIOBJ::default()
            } else {
                SelectObject(hdc, HGDIOBJ(font.0))
            };
            if !font.is_invalid() {
                let _ = SetBkMode(hdc, TRANSPARENT);
                let _ = SetTextColor(hdc, COLORREF(BADGE_WHITE));
                let mut text: Vec<u16> = digits.encode_utf16().collect();
                let mut rect = RECT {
                    left: 0,
                    top: 0,
                    right: size,
                    bottom: size,
                };
                let _ = DrawTextW(
                    hdc,
                    &mut text,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                let _ = SelectObject(hdc, old_font);
                let _ = DeleteObject(HGDIOBJ(font.0));
            }

            // GDI drawing does not populate the alpha byte of a 32-bit DIB
            // and leaves the background black: make every non-black pixel
            // opaque and build the 1-bit AND mask with 1 for transparent.
            let pixel_count = (size as usize) * (size as usize);
            let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, pixel_count * 4);
            let mask_stride = ((size as usize) + 15) / 16 * 2;
            let mut mask_bits = vec![0u8; mask_stride * size as usize];
            for y in 0..size as usize {
                for x in 0..size as usize {
                    let index = (y * size as usize + x) * 4;
                    let opaque =
                        pixels[index] != 0 || pixels[index + 1] != 0 || pixels[index + 2] != 0;
                    pixels[index + 3] = if opaque { 255 } else { 0 };
                    if !opaque {
                        mask_bits[y * mask_stride + x / 8] |= 0x80 >> (x % 8);
                    }
                }
            }
            let mask_bitmap = CreateBitmap(
                size,
                size,
                1,
                1,
                Some(mask_bits.as_ptr() as *const c_void),
            );
            let _ = SelectObject(hdc, old_bitmap);
            let _ = DeleteDC(hdc);
            if mask_bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(color_bitmap.0));
                return Err("CreateBitmap for the AND mask failed".to_string());
            }

            let info = ICONINFO {
                fIcon: TRUE,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask_bitmap,
                hbmColor: color_bitmap,
            };
            let icon = CreateIconIndirect(&info);
            let _ = DeleteObject(HGDIOBJ(mask_bitmap.0));
            let _ = DeleteObject(HGDIOBJ(color_bitmap.0));
            icon.map_err(|error| format!("CreateIconIndirect failed: {error}"))
        }
    }

    fn create_taskbar() -> Result<ITaskbarList3, String> {
        unsafe {
            let taskbar: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)
                    .map_err(|error| format!("CoCreateInstance failed: {error}"))?;
            taskbar
                .HrInit()
                .map_err(|error| format!("ITaskbarList3::HrInit failed: {error}"))?;
            Ok(taskbar)
        }
    }

    pub(super) fn run_worker(hwnd: isize, receiver: Receiver<(u32, String)>) {
        let hwnd = HWND(hwnd as *mut c_void);
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let com_ready = com.is_ok();
            if !com_ready {
                eprintln!("taskbar_overlay: CoInitializeEx failed: {com:?}");
            }
            let mut taskbar: Option<ITaskbarList3> = None;
            let mut taskbar_logged = false;
            let mut icon_logged = false;
            let mut overlay_logged = false;
            let mut current_icon: Option<HICON> = None;

            while let Ok((count, description)) = receiver.recv() {
                if taskbar.is_none() {
                    match create_taskbar() {
                        Ok(created) => taskbar = Some(created),
                        Err(error) => {
                            if !taskbar_logged {
                                eprintln!("taskbar_overlay: {error}");
                                taskbar_logged = true;
                            }
                            continue;
                        }
                    }
                }
                let Some(taskbar) = taskbar.as_ref() else {
                    continue;
                };
                if count == 0 {
                    if let Err(error) =
                        taskbar.SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null())
                    {
                        if !overlay_logged {
                            eprintln!("taskbar_overlay: clearing the overlay failed: {error}");
                            overlay_logged = true;
                        }
                    }
                    if let Some(icon) = current_icon.take() {
                        let _ = DestroyIcon(icon);
                    }
                    continue;
                }
                let size = icon_size(hwnd);
                match create_badge_icon(size, count) {
                    Ok(icon) => {
                        let rendered = wide(&description);
                        match taskbar.SetOverlayIcon(hwnd, icon, PCWSTR(rendered.as_ptr())) {
                            Ok(()) => {
                                if let Some(old) = current_icon.replace(icon) {
                                    let _ = DestroyIcon(old);
                                }
                            }
                            Err(error) => {
                                if !overlay_logged {
                                    eprintln!(
                                        "taskbar_overlay: SetOverlayIcon failed: {error}"
                                    );
                                    overlay_logged = true;
                                }
                                let _ = DestroyIcon(icon);
                            }
                        }
                    }
                    Err(error) => {
                        if !icon_logged {
                            eprintln!("taskbar_overlay: drawing the badge failed: {error}");
                            icon_logged = true;
                        }
                    }
                }
            }

            // Channel closed: clear the overlay and release every handle on
            // this same STA thread.
            if let Some(taskbar) = taskbar.as_ref() {
                let _ = taskbar.SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null());
            }
            if let Some(icon) = current_icon.take() {
                let _ = DestroyIcon(icon);
            }
            drop(taskbar);
            if com_ready {
                CoUninitialize();
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::platform::create_badge_icon;
    use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[test]
    fn drawing_a_badge_creates_and_releases_a_non_null_icon() {
        for (size, count) in [(16, 1), (24, 12), (32, 123)] {
            let icon = create_badge_icon(size, count).expect("icon creation must succeed");
            assert!(!icon.0.is_null(), "the badge icon handle is non-null");
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }
}
