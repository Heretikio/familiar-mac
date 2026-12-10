//! Screen capture (DESIGN 9.1, M3): the only file that may name
//! ScreenCaptureKit (scripts/lint.sh `CAPTURE_FILE`).
//!
//! - Every capture first asks `CGPreflightScreenCaptureAccess()`, the
//!   silent check; without the grant no ScreenCaptureKit call is made at all
//!   (it could raise the system's prompt). The prompting call never appears
//!   here: it belongs to the app's onboarding (`prompter.rs`).
//! - A window is captured by itself with
//!   `SCContentFilter(desktopIndependentWindow:)`, so covered and background
//!   windows capture without being raised. A display is captured with a
//!   filter that leaves out the windows of the processes and the window ids
//!   the engine names (Familiar's own and every refused app's).
//! - The cursor is never in the image; a zoom asks for its region through
//!   the configuration's source rectangle; the size is the one
//!   [`CaptureOpts::image_size`] gives, so the system scales.
//! - Completion handlers are block2 blocks feeding a channel, waited on with
//!   a timeout (DESIGN 19.7 item 7). The image is copied out as RGBA inside
//!   the handler, so no Objective-C object crosses threads.
//! - Encoding goes through AppKit's `NSBitmapImageRep` (PNG, JPEG with a
//!   compression factor), so no image crate is needed.
//!
//! None of it runs in `cargo test`: a test process would borrow the
//! terminal's grant (DESIGN 19.8). Displays come from CoreGraphics, which
//! needs no permission.

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use fm_ax_api::capture::{CaptureErr, CaptureOpts, Display, Encoding, Image};
use fm_ax_api::{Pid, Rect};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImageCompressionFactor};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGDirectDisplayID,
    CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGGetActiveDisplayList, CGImage,
    CGImageAlphaInfo, CGMainDisplayID, CGPreflightScreenCaptureAccess,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCScreenshotManager, SCShareableContent, SCStreamConfiguration,
    SCWindow,
};

/// How long one capture may take, content listing included.
const TIMEOUT: Duration = Duration::from_secs(10);

/// `kCGBitmapByteOrder32Big`: bytes in memory are R, G, B, A.
const BYTE_ORDER_32_BIG: u32 = 4 << 12;

/// The silent Screen Recording check. Never prompts, never lists the app in
/// System Settings.
pub(crate) fn allowed() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// The active displays from CoreGraphics (no permission needed): frames in
/// global top-left points, backing scale from the display mode.
pub(crate) fn displays() -> Vec<Display> {
    let mut ids: [CGDirectDisplayID; 32] = [0; 32];
    let mut n: u32 = 0;
    // SAFETY: both pointers are valid for the sizes given.
    let e = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if e.0 != 0 {
        return Vec::new();
    }
    let main = CGMainDisplayID();
    ids[..n as usize]
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            let mode = CGDisplayCopyDisplayMode(id);
            let px = CGDisplayMode::pixel_width(mode.as_deref()) as f64;
            Display {
                id,
                frame: Rect::new(b.origin.x, b.origin.y, b.size.width, b.size.height),
                scale: if b.size.width > 0.0 && px > 0.0 {
                    px / b.size.width
                } else {
                    1.0
                },
                main: id == main,
            }
        })
        .collect()
}

fn error_text(e: *mut NSError) -> String {
    // SAFETY: a non-null NSError handed to a completion handler is valid
    // for the handler's duration.
    match unsafe { e.as_ref() } {
        Some(e) => e.localizedDescription().to_string(),
        None => "the system gave no reason".into(),
    }
}

/// The pixels of `img` as RGBA, drawn into our own bitmap (whatever the
/// image's own layout).
fn rgba_of(img: &CGImage) -> Result<Image, CaptureErr> {
    let w = CGImage::width(Some(img));
    let h = CGImage::height(Some(img));
    if w == 0 || h == 0 {
        return Err(CaptureErr::Failed("the capture was empty".into()));
    }
    let mut buf = vec![0u8; w * h * 4];
    let space = CGColorSpace::new_device_rgb()
        .ok_or_else(|| CaptureErr::Failed("no RGB colour space".into()))?;
    // SAFETY: `buf` holds `h` rows of `w * 4` bytes and outlives the context.
    let ctx = unsafe {
        CGBitmapContextCreate(
            buf.as_mut_ptr() as *mut c_void,
            w,
            h,
            8,
            w * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0 | BYTE_ORDER_32_BIG,
        )
    }
    .ok_or_else(|| CaptureErr::Failed("could not make a bitmap".into()))?;
    let rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: w as f64,
            height: h as f64,
        },
    };
    CGContext::draw_image(Some(&ctx), rect, Some(img));
    drop(ctx);
    Ok(Image {
        width: w as u32,
        height: h as u32,
        rgba: buf,
    })
}

/// What a capture asks ScreenCaptureKit for, made from the shareable
/// content inside its completion handler.
type Make =
    dyn Fn(
        &SCShareableContent,
    ) -> Result<(Retained<SCContentFilter>, Retained<SCStreamConfiguration>), CaptureErr>;

/// Lists the shareable content, builds the filter and configuration with
/// `make`, takes one screenshot, and waits for its pixels.
fn capture(make: Box<Make>) -> Result<Image, CaptureErr> {
    // Never a ScreenCaptureKit call without the grant.
    if !allowed() {
        return Err(CaptureErr::NotAllowed);
    }
    let (tx, rx) = mpsc::channel::<Result<Image, CaptureErr>>();
    let listed = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let tx = tx.clone();
            // SAFETY: a non-null content object is valid for the handler.
            let Some(content) = (unsafe { content.as_ref() }) else {
                let _ = tx.send(Err(CaptureErr::Failed(error_text(error))));
                return;
            };
            let (filter, config) = match make(content) {
                Ok(x) => x,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let shot = RcBlock::new(move |img: *mut CGImage, error: *mut NSError| {
                // SAFETY: a non-null image is valid for the handler; its pixels
                // are copied out before it returns.
                let r = match unsafe { img.as_ref() } {
                    Some(i) => rgba_of(i),
                    None => Err(CaptureErr::Failed(error_text(error))),
                };
                let _ = tx.send(r);
            });
            // SAFETY: filter and configuration are fully built; the handler is
            // copied by the callee.
            unsafe {
                SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                    &filter,
                    &config,
                    Some(&shot),
                );
            }
        },
    );
    // SAFETY: the handler is copied by the callee and called once.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&listed) };
    rx.recv_timeout(TIMEOUT).unwrap_or(Err(CaptureErr::Timeout))
}

/// The configuration: our size, our region, no cursor.
fn config(full: CGSize, opts: &CaptureOpts) -> Retained<SCStreamConfiguration> {
    let area = opts
        .region
        .unwrap_or(Rect::new(0.0, 0.0, full.width, full.height));
    let (w, h) = opts.image_size(area.w, area.h);
    // SAFETY: plain property setters on a new configuration.
    unsafe {
        let c = SCStreamConfiguration::new();
        c.setWidth(w as usize);
        c.setHeight(h as usize);
        c.setShowsCursor(!opts.hide_cursor);
        c.setScalesToFit(true);
        c.setIgnoreShadowsSingleWindow(true);
        if let Some(r) = opts.region {
            c.setSourceRect(CGRect {
                origin: CGPoint { x: r.x, y: r.y },
                size: CGSize {
                    width: r.w,
                    height: r.h,
                },
            });
        }
        c
    }
}

/// One window by its id, by itself.
pub(crate) fn capture_window(window_id: u32, opts: &CaptureOpts) -> Result<Image, CaptureErr> {
    let opts = *opts;
    capture(Box::new(move |content| {
        // SAFETY: reading the listed windows and their ids.
        let win: Option<Retained<SCWindow>> =
            unsafe { content.windows().iter().find(|w| w.windowID() == window_id) };
        let Some(win) = win else {
            return Err(CaptureErr::NotFound);
        };
        // SAFETY: a window from the content just listed.
        let (filter, frame) = unsafe {
            (
                SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &win),
                win.frame(),
            )
        };
        Ok((filter, config(frame.size, &opts)))
    }))
}

/// One display, leaving out the windows of `exclude_pids` and the windows
/// `exclude_window_ids`.
pub(crate) fn capture_display(
    display_id: u32,
    exclude_pids: &[Pid],
    exclude_window_ids: &[u32],
    opts: &CaptureOpts,
) -> Result<Image, CaptureErr> {
    let opts = *opts;
    let pids = exclude_pids.to_vec();
    let ids = exclude_window_ids.to_vec();
    capture(Box::new(move |content| {
        // SAFETY: reading the listed displays and windows.
        unsafe {
            let display: Option<Retained<SCDisplay>> = content
                .displays()
                .iter()
                .find(|d| d.displayID() == display_id);
            let Some(display) = display else {
                return Err(CaptureErr::NotFound);
            };
            let excluded: Vec<Retained<SCWindow>> = content
                .windows()
                .iter()
                .filter(|w| {
                    ids.contains(&w.windowID())
                        || w.owningApplication()
                            .is_some_and(|a| pids.contains(&a.processID()))
                })
                .collect();
            let excluded = NSArray::from_retained_slice(&excluded);
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &excluded,
            );
            Ok((filter, config(display.frame().size, &opts)))
        }
    }))
}

/// PNG or JPEG through `NSBitmapImageRep` (DECISIONS provisional "M3 and M4
/// build packages" item 2).
pub(crate) fn encode(img: &Image, enc: Encoding) -> Result<Vec<u8>, String> {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 || img.rgba.len() != w * h * 4 {
        return Err("the image is empty or malformed".into());
    }
    let mut buf = img.rgba.clone();
    let space = CGColorSpace::new_device_rgb().ok_or("no RGB colour space")?;
    // SAFETY: `buf` holds the image and outlives the context; the image
    // made from the context copies the pixels.
    let ctx = unsafe {
        CGBitmapContextCreate(
            buf.as_mut_ptr() as *mut c_void,
            w,
            h,
            8,
            w * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0 | BYTE_ORDER_32_BIG,
        )
    }
    .ok_or("could not make a bitmap")?;
    let cg = CGBitmapContextCreateImage(Some(&ctx)).ok_or("could not make an image")?;
    drop(ctx);
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg);
    let (kind, props): (
        NSBitmapImageFileType,
        Retained<NSDictionary<NSString, AnyObject>>,
    ) = match enc {
        Encoding::Png => (NSBitmapImageFileType::PNG, NSDictionary::new()),
        Encoding::Jpeg(q) => {
            let factor = NSNumber::new_f64(q.clamp(1, 100) as f64 / 100.0);
            // SAFETY: a static AppKit key.
            let key = unsafe { NSImageCompressionFactor };
            (
                NSBitmapImageFileType::JPEG,
                NSDictionary::from_slices(&[key], &[&*factor as &AnyObject]),
            )
        }
    };
    // SAFETY: a valid rep and a property dictionary of AppKit keys.
    let data = unsafe { rep.representationUsingType_properties(kind, &props) }
        .ok_or("AppKit could not encode the image")?;
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only what needs no permission and calls no ScreenCaptureKit
    // function: the display list and the encoder (DESIGN 19.8).

    #[test]
    fn displays_have_a_main_one_with_a_frame() {
        let ds = displays();
        if ds.is_empty() {
            return; // no GUI session (a build host)
        }
        assert!(ds.iter().any(|d| d.main));
        assert!(ds.iter().all(|d| !d.frame.is_empty() && d.scale >= 1.0));
    }

    #[test]
    fn encodes_png_and_jpeg() {
        let img = Image::filled(8, 6, [200, 30, 40, 255]);
        let png = encode(&img, Encoding::Png).unwrap();
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        let jpg = encode(&img, Encoding::Jpeg(80)).unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8]));
        assert!(encode(&Image::filled(0, 0, [0; 4]), Encoding::Png).is_err());
    }
}
