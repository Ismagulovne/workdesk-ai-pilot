//! macOS: снимок одного окна через ScreenCaptureKit. Прежний способ (CGWindowListCreateImage) Apple
//! объявила устаревшим; он остался только для macOS до 14, где снимка одного окна здесь ещё нет.

use block2::RcBlock;
use image::RgbaImage;
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration};
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

type Shot = Result<RgbaImage, String>;

/// Есть ли в этой версии macOS снимок одного окна.
pub fn available() -> bool {
    objc2::available!(macos = 14.0)
}

/// Снимок окна в пикселях его экрана: на Retina вдвое больше размера в точках.
/// Без тени, курсора и чужих окон, даже если окно чем-то закрыто.
pub fn window(id: u32) -> Shot {
    // Без этого вызова в программе без окон система может оборвать снимок.
    objc2_core_graphics::CGMainDisplayID();
    let (tx, rx) = channel::<Shot>();
    let found = RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
        if let Err(e) = unsafe { start(c, e, id, &tx) } {
            let _ = tx.send(Err(e));
        }
    });
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, false, &found,
        );
    }
    // Ответ приходит в другом потоке. Не пришёл - отказ, а не вечное ожидание.
    rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| Err("macOS не ответила на запрос снимка".into()))
}

unsafe fn start(c: *mut SCShareableContent, e: *mut NSError, id: u32, tx: &Sender<Shot>) -> Result<(), String> {
    let content = c.as_ref().ok_or_else(|| reason(e))?;
    let all = content.windows();
    let w = all.iter().find(|w| w.windowID() == id).ok_or("окна нет в списке доступных для снимка")?;
    let filter = SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &w);
    let (pw, ph) = pixels(filter.contentRect().size, filter.pointPixelScale());
    let conf: Retained<SCStreamConfiguration> = SCStreamConfiguration::new();
    conf.setWidth(pw);
    conf.setHeight(ph);
    conf.setShowsCursor(false);
    conf.setIgnoreShadowsSingleWindow(true);
    if objc2::available!(macos = 14.2) {
        // Иначе снимок растёт под дочерние окна, и координаты нажатий сдвигаются.
        conf.setIncludeChildWindows(false);
    }
    let tx = tx.clone();
    let done = RcBlock::new(move |img: *mut CGImage, e: *mut NSError| {
        let r = img.as_ref().ok_or_else(|| reason(e)).and_then(rgba);
        let _ = tx.send(r);
    });
    SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&filter, &conf, Some(&done));
    Ok(())
}

unsafe fn reason(e: *mut NSError) -> String {
    e.as_ref().map_or("причина неизвестна".into(), |e| e.localizedDescription().to_string())
}

/// Размер снимка в пикселях по размеру окна в точках и масштабу экрана.
fn pixels(size: CGSize, scale: f32) -> (usize, usize) {
    let s = if scale > 0.0 { scale as f64 } else { 1.0 };
    let px = |v: f64| ((v * s).round() as usize).max(1);
    (px(size.width), px(size.height))
}

/// Картинка системы в RGBA. Рисуем в свой буфер: порядок байтов и отступы в строках у системы разные.
fn rgba(img: &CGImage) -> Shot {
    let (w, h) = (CGImage::width(Some(img)), CGImage::height(Some(img)));
    let mut out = RgbaImage::new(w as u32, h as u32);
    let space = CGColorSpace::new_device_rgb();
    let ctx = unsafe {
        CGBitmapContextCreate(
            out.as_mut_ptr().cast(), w, h, 8, w * 4, space.as_deref(), CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .ok_or("не удалось подготовить место под снимок")?;
    let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } };
    CGContext::draw_image(Some(&ctx), rect, Some(img));
    drop(ctx); // после этого в буфер никто не пишет
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::{CGBitmapContextCreateImage, CGImageByteOrderInfo};

    #[test]
    fn retina_pixels() {
        let s = CGSize { width: 600.0, height: 400.5 };
        assert_eq!(pixels(s, 2.0), (1200, 801));
        assert_eq!(pixels(s, 1.0), (600, 401));
        assert_eq!(pixels(s, 0.0), (600, 401), "масштаб неизвестен");
    }

    /// Система отдаёт BGRA с отступами в конце строк: цвета и строки не должны перепутаться.
    #[test]
    fn system_image_to_rgba() {
        const ROW: usize = 64; // 3 пикселя - это 12 байт, остальное отступ
        let mut raw = [0xEEu8; ROW * 2];
        let px = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [10, 20, 30], [40, 50, 60], [70, 80, 90]];
        for (i, [r, g, b]) in px.iter().enumerate() {
            let at = (i / 3) * ROW + (i % 3) * 4;
            raw[at..at + 4].copy_from_slice(&[*b, *g, *r, 255]);
        }
        let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
        let space = CGColorSpace::new_device_rgb();
        let ctx = unsafe { CGBitmapContextCreate(raw.as_mut_ptr().cast(), 3, 2, 8, ROW, space.as_deref(), info) };
        let img = CGBitmapContextCreateImage(ctx.as_deref()).unwrap();
        let out = rgba(&img).unwrap();
        assert_eq!(out.dimensions(), (3, 2));
        for (i, [r, g, b]) in px.iter().enumerate() {
            assert_eq!(out.get_pixel(i as u32 % 3, i as u32 / 3).0, [*r, *g, *b, 255], "пиксель {i}");
        }
    }
}
