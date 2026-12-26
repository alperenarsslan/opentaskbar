//! Preview chips have straight alpha. Direct2D flyouts use premultiplied BGRA.
use image::RgbaImage;
use std::path::PathBuf;

#[derive(Clone, Copy)]
pub enum Mode {
    Empty,
    Populated,
}

pub fn output() -> PathBuf {
    let git = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .expect("locate main checkout");
    assert!(git.status.success());
    let common = String::from_utf8(git.stdout).unwrap();
    let path = std::path::Path::new(common.trim())
        .parent()
        .unwrap()
        .join(".reports/visual-controls");
    std::fs::create_dir_all(&path).unwrap();
    path
}

pub fn render(
    mode: Mode,
    group: &str,
    mut draw: impl FnMut(bool, bool, f32) -> Vec<(String, RgbaImage)>,
) {
    opentaskbar_core::i18n::set_language("tr-TR");
    opentaskbar_design::fonts::ensure_inter_fonts();
    let dir = output();
    let (_, monitor_scale) = opentaskbar_ui::flyout::monitor_work_area_and_dpi(10, 10, || 1.0);
    println!("Native monitor scale {monitor_scale}, render scales 1, 1.25, 1.5, 2");
    let state = match mode {
        Mode::Empty => "empty",
        Mode::Populated => "populated",
    };
    for dark in [false, true] {
        let theme = if dark { "dark" } else { "light" };
        for glass in [false, true] {
            let finish = if glass { "glass" } else { "opaque" };
            let prefix = format!("{group}-{state}-{theme}-{finish}");
            let images = draw(dark, glass, 1.0);
            // Only the native-size contact sheets are archived. Exercise the same
            // D2D paths at fractional DPI without resampling a baseline bitmap.
            for scale in [1.25, 1.5, 2.0] {
                let scaled = draw(dark, glass, scale);
                assert_eq!(scaled.len(), images.len());
                for (id, img) in &scaled {
                    let (_, base) = images.iter().find(|(key, _)| key == id).unwrap();
                    assert!(
                        (img.width() as f32 - base.width() as f32 * scale).abs() <= 3.0,
                        "{prefix} {id} {scale} invalid width"
                    );
                    assert!(
                        img.height() > base.height(),
                        "{prefix} {id} {scale} invalid height"
                    );
                    assert!(
                        img.pixels().any(|px| px[3] > 100),
                        "{prefix} {id} {scale} transparent"
                    );
                }
            }
            let mut page = 0;
            let mut start = 0;
            while start < images.len() {
                let mut positions = Vec::new();
                let (mut x, mut y, mut bottom, mut width) = (12, 12, 0, 0);
                for (id, img) in &images[start..] {
                    assert!(
                        img.pixels().any(|p| p[3] > 100),
                        "{prefix} {id}: blank image"
                    );
                    if x + img.width() > 1590 {
                        x = 12;
                        y = bottom + 12;
                    }
                    if y + img.height() > 1220 && !positions.is_empty() {
                        break;
                    }
                    positions.push((x, y));
                    bottom = bottom.max(y + img.height());
                    x += img.width() + 12;
                    width = width.max(x);
                }
                let mut sheet = RgbaImage::from_fn(width, bottom + 12, |x, y| {
                    let tone = if dark { 32 } else { 241 };
                    let v = if glass {
                        (((x + y) % 650).abs_diff(325) / 24) as u8
                    } else {
                        0
                    };
                    image::Rgba([tone + v, tone, tone - v, 255])
                });
                let mut ids = Vec::new();
                for (x, y) in positions {
                    let (id, img) = &images[start];
                    if group == "dock" {
                        image::imageops::overlay(&mut sheet, img, i64::from(x), i64::from(y));
                    } else {
                        for (i, j, p) in img.enumerate_pixels() {
                            let base = sheet.get_pixel_mut(x + i, y + j);
                            for c in 0..3 {
                                let behind =
                                    (u16::from(base[c]) * u16::from(255 - p[3]) + 127) / 255;
                                base[c] = p[c].saturating_add(behind as u8);
                            }
                        }
                    }
                    ids.push(id.as_str());
                    start += 1;
                }
                present(&sheet);
                for pixel in sheet.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                sheet
                    .save(dir.join(format!("{prefix}-{page}.png")))
                    .unwrap();
                println!("AUDIT {prefix}-{page} {}", ids.join(","));
                page += 1;
            }
        }
    }
}

fn present(sheet: &RgbaImage) {
    use opentaskbar_design::d2d::DibBuffer;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
    let (rect, _) = opentaskbar_ui::flyout::monitor_work_area_and_dpi(10, 10, || 1.0);
    let (width, height) = (sheet.width() as i32, sheet.height() as i32);
    // SAFETY: This test exclusively owns the window and its DC. The source is a
    // tightly packed BGRA image with exactly the DIB dimensions.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            opentaskbar_core::wide("STATIC").as_ptr(),
            null(),
            WS_POPUP | WS_VISIBLE,
            rect.left + 12,
            rect.top + 12,
            width,
            height,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!hwnd.is_null());
        UpdateWindow(hwnd);
        let dc = GetDC(hwnd);
        let ok = DibBuffer::new(dc, width, height).is_some_and(|dib| {
            if sheet.len() != dib.byte_len() {
                return false;
            }
            std::ptr::copy_nonoverlapping(sheet.as_ptr(), dib.bits().cast::<u8>(), sheet.len());
            let copied = BitBlt(dc, 0, 0, width, height, dib.dc(), 0, 0, SRCCOPY);
            GdiFlush();
            copied != 0 && IsWindowVisible(hwnd) != 0
        });
        ReleaseDC(hwnd, dc);
        assert_ne!(DestroyWindow(hwnd), 0);
        assert!(ok);
    }
}
