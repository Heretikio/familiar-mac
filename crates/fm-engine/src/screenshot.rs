//! Screenshots and zoom (DESIGN 9.1, 9.2): `mac_computer` with `screenshot`
//! or `zoom`, of a window or a display.
//!
//! - Only after the platform's silent Screen Recording check; otherwise
//!   `permission_missing` and nothing is captured. The `screenshots`
//!   setting (`Refusals::screenshots_allowed`) can turn them off.
//! - Window captures go through the window's own id (covered windows
//!   capture without being raised); a refused window is `refused_app`.
//!   Display captures leave out Familiar's own windows and every refused
//!   app's windows.
//! - 1 pixel per point, long edge capped at 1,568 px, then `scale` (0.1 to
//!   1); a zoom shows `region` at up to 2 pixels per point under the same
//!   cap. PNG for windows, JPEG quality 80 for displays.
//! - The result states the frame and, when pixels and points differ, the
//!   factor (9.2), byte for byte as pinned in `tests/screenshot.rs`.
//! - `save_to_disk` writes `<caches>/shots/<session>/s<n>.<ext>`; the app
//!   clears files older than 7 days at start ([`prune_shots`]).
//! - The audit gets the image's size and SHA-256, never the image.

use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, SystemTime};

use fm_ax_api::capture::{CaptureErr, CaptureOpts, Display, Encoding};
use fm_ax_api::{AxBackend, Clock, Platform, Rect};
use fm_proto::audit::AuditShot;
use fm_proto::errors::ErrorCode;
use fm_proto::handler::{AuditFacts, CallContext};
use fm_proto::os::{PRODUCT, TOOL_PREFIX, localize};
use fm_proto::results::ImageBlock;
use fm_proto::tools::ComputerArgs;

use crate::computer::Shown;
use crate::frames::{Frame, FrameTarget};
use crate::geometry::{display_of_rect, display_ref, parse_display};
use crate::roles::quoted;
use crate::target::Target;
use crate::{Done, Engine, Fail, Res, err};

/// The longest image edge, in pixels (DESIGN 9.1).
pub const LONG_EDGE: u32 = 1568;
/// Pixels per point of a zoom, at most.
pub const ZOOM_PX_PER_PT: f64 = 2.0;
/// JPEG quality for display captures.
pub const JPEG_QUALITY: u8 = 80;
/// How long saved screenshots are kept.
pub const SHOTS_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

static SHOTS_ROOT: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Where `save_to_disk` writes (the app sets it at start from
/// `fm_proto::paths::Env::shots_dir`); `EngineConfig::shots_dir` wins.
pub fn set_shots_root(dir: PathBuf) {
    *SHOTS_ROOT.write().unwrap_or_else(|p| p.into_inner()) = Some(dir);
}

fn shots_root() -> Option<PathBuf> {
    SHOTS_ROOT.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Removes saved screenshots older than `max_age` under `dir` (files by
/// their modification time, then session folders left empty). Returns how
/// many files went. A missing folder is not an error.
pub fn prune_shots(dir: &Path, now: SystemTime, max_age: Duration) -> std::io::Result<usize> {
    let mut removed = 0;
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let old = |p: &Path| {
        std::fs::symlink_metadata(p)
            .and_then(|m| m.modified())
            .map(|t| now.duration_since(t).unwrap_or_default() > max_age)
            .unwrap_or(false)
    };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            for f in std::fs::read_dir(&p)?.flatten() {
                let fp = f.path();
                if f.file_type().is_ok_and(|t| t.is_file()) && old(&fp) {
                    std::fs::remove_file(&fp)?;
                    removed += 1;
                }
            }
            if std::fs::read_dir(&p)?.next().is_none() {
                let _ = std::fs::remove_dir(&p);
            }
        } else if ft.is_file() && old(&p) {
            std::fs::remove_file(&p)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Lowercase hex SHA-256 (FIPS 180-4), for the audit.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(v);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// Standard base64 with padding, for MCP image blocks.
pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A factor as the result shows it: at most three decimals, no trailing
/// zeros (`1.148`, `0.5`, `2`).
pub(crate) fn factor_text(f: f64) -> String {
    let s = format!("{f:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_string()
}

/// A size in points as the result shows it (`1800x1100`).
fn size_text(w: f64, h: f64) -> String {
    format!("{}x{}", w.round() as i64, h.round() as i64)
}

/// What the frame of a result is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameKind {
    Window,
    Display,
}

impl FrameKind {
    fn word(&self) -> &'static str {
        match self {
            FrameKind::Window => "window",
            FrameKind::Display => "display",
        }
    }
}

/// The first line of a screenshot or zoom result (DESIGN 9.2):
///
/// `Screenshot s3 of w4821 "Untitled" (TextEdit). Frame: window points, 1800x1100. Image: 1568x958 px (1 px = 1.148 pt). Send coordinates in window points, not image pixels.`
///
/// When image pixels equal points (a window under the cap, no scale) the
/// image part is one short sentence: `Image: 900x700 px, 1 px = 1 pt.`
#[allow(clippy::too_many_arguments)]
pub(crate) fn result_line(
    zoom: Option<Rect>,
    id: u64,
    what: &str,
    kind: FrameKind,
    frame: (f64, f64),
    image: (u32, u32),
    factor: f64,
    always_factor: bool,
) -> String {
    let head = match zoom {
        None => format!("Screenshot s{id} of {what}."),
        Some(r) => format!(
            "Zoom s{id} of {what}: region ({}, {}) to ({}, {}).",
            r.x.round() as i64,
            r.y.round() as i64,
            (r.x + r.w).round() as i64,
            (r.y + r.h).round() as i64
        ),
    };
    let frame_part = format!(
        "Frame: {} points, {}.",
        kind.word(),
        size_text(frame.0, frame.1)
    );
    let equal = (factor - 1.0).abs() < 0.0005 && zoom.is_none() && !always_factor;
    let image_part = if equal {
        format!("Image: {}x{} px, 1 px = 1 pt.", image.0, image.1)
    } else {
        format!(
            "Image: {}x{} px (1 px = {} pt). Send coordinates in {} points, not image pixels.",
            image.0,
            image.1,
            factor_text(factor),
            kind.word()
        )
    };
    format!("{head} {frame_part} {image_part}")
}

/// Pixels per point for an area whose long edge is `long_pt` points: up to
/// `max_ppp`, so the long edge stays under [`LONG_EDGE`], times `scale`.
pub(crate) fn px_per_pt(long_pt: f64, max_ppp: f64, scale: f64) -> f64 {
    let cap = if long_pt > 0.0 {
        (LONG_EDGE as f64 / long_pt).min(max_ppp)
    } else {
        max_ppp
    };
    cap * scale
}

/// The `region` argument `[x0, y0, x1, y1]` as a rectangle inside a frame
/// of `size` points.
fn region_rect(r: [f64; 4], size: (f64, f64)) -> Result<Rect, Fail> {
    let (x0, x1) = (r[0].min(r[2]).max(0.0), r[0].max(r[2]).min(size.0));
    let (y0, y1) = (r[1].min(r[3]).max(0.0), r[1].max(r[3]).min(size.1));
    if !(x1 - x0 >= 1.0 && y1 - y0 >= 1.0) || r.iter().any(|v| !v.is_finite()) {
        return Err(err(
            ErrorCode::InvalidArgs,
            format!(
                "region [{}, {}, {}, {}] holds no area inside the frame ({}); give [x0, y0, x1, y1] in frame points.",
                r[0],
                r[1],
                r[2],
                r[3],
                size_text(size.0, size.1)
            ),
        ));
    }
    Ok(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn capture_error(e: CaptureErr, what: &str) -> Fail {
    match e {
        CaptureErr::NotAllowed => no_screen_recording(),
        CaptureErr::NotFound => err(
            ErrorCode::WindowNotFound,
            format!("{what} could not be captured: it is closed, minimized or on another Space."),
        ),
        other => err(
            ErrorCode::Internal,
            format!("the capture of {what} failed: {other}."),
        ),
    }
}

fn no_screen_recording() -> Fail {
    err(
        ErrorCode::PermissionMissing,
        localize(
            "Screen Recording is not granted to Familiar for Mac, so it cannot take screenshots.",
        ),
    )
}

/// What the capture should show, and how the result names it.
struct Plan {
    target: FrameTarget,
    what: String,
    kind: FrameKind,
    /// The frame's top-left in global points and its size.
    origin: (f64, f64),
    size: (f64, f64),
    display: Option<u32>,
    audit: Option<fm_proto::audit::AuditTarget>,
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// `screenshot` or `zoom` (`zoom` true).
    pub(crate) fn screenshot(&self, ctx: &CallContext, a: &ComputerArgs, zoom: bool) -> Res<Shown> {
        // Not built on this system (Linux today): no permission to ask for.
        if !self.platform.can_capture() {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!(
                    "screenshots are not available in {PRODUCT} yet; work from the accessibility tree with {TOOL_PREFIX}read, {TOOL_PREFIX}find and {TOOL_PREFIX}menu_list, and tell the user when a window shows too little."
                ),
            ));
        }
        if !self.refusals.screenshots_allowed() {
            return Err(err(
                ErrorCode::Denied,
                format!("screenshots are turned off in {PRODUCT}'s settings."),
            ));
        }
        // The silent preflight: nothing is captured without the grant.
        if !self.platform.screen_capture_allowed() {
            return Err(no_screen_recording());
        }
        if a.coordinate.is_some() || a.start_coordinate.is_some() {
            return Err(err(
                ErrorCode::InvalidArgs,
                "a screenshot takes no coordinate; send window or display, and region for zoom.",
            ));
        }
        if !zoom && a.region.is_some() {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!(
                    "region is for zoom: call {TOOL_PREFIX}computer with action zoom and region [x0, y0, x1, y1]."
                ),
            ));
        }
        let scale = a.scale.unwrap_or(1.0);
        if !(0.1..=1.0).contains(&scale) {
            return Err(err(
                ErrorCode::InvalidArgs,
                format!("scale must be 0.1 to 1, not {scale}."),
            ));
        }
        let displays = self.platform.displays();
        let (plan, target) = if let Some(d) = &a.display {
            if a.window.is_some() || a.element.is_some() {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    "give window (or ref) or display, not both.",
                ));
            }
            let d = *parse_display(&displays, d).map_err(|m| {
                err(
                    ErrorCode::InvalidArgs,
                    format!("{d:?} is not a display: {m}."),
                )
            })?;
            (self.display_plan(&d), None)
        } else {
            let t = match &a.element {
                Some(r) => {
                    let res = self.resolve_ref(ctx, r)?;
                    self.check_target(&res.target)?;
                    self.remember(ctx, &res.target);
                    res.target
                }
                None => self.target_window(ctx, a.window.as_deref(), None)?,
            };
            (self.window_plan(&t, &displays)?, Some(t))
        };
        let region = match (zoom, a.region) {
            (true, Some(r)) => Some(region_rect(r, plan.size)?),
            (true, None) => {
                return Err(err(
                    ErrorCode::InvalidArgs,
                    "zoom needs region [x0, y0, x1, y1] in frame points.",
                ));
            }
            (false, _) => None,
        };
        let area = region.unwrap_or(Rect::new(0.0, 0.0, plan.size.0, plan.size.1));
        let max_ppp = if zoom { ZOOM_PX_PER_PT } else { 1.0 };
        let opts = CaptureOpts {
            region,
            px_per_pt: px_per_pt(area.w.max(area.h), max_ppp, scale),
            max_long_edge: LONG_EDGE,
            hide_cursor: true,
        };
        let mut img = match plan.target {
            FrameTarget::Window { window, .. } => self.platform.capture_window(window, &opts),
            FrameTarget::Display { id } => {
                let (pids, wins) = self.capture_exclusions();
                self.platform.capture_display(id, &pids, &wins, &opts)
            }
        }
        .map_err(|e| capture_error(e, &plan.what).with_target(plan.audit.clone()))?;
        let factor = if img.width > 0 {
            area.w / img.width as f64
        } else {
            1.0
        };
        // Marks: numbered outlines over the window's interactive elements.
        let mut mark_lines = Vec::new();
        let mut mark_map: Option<Vec<(usize, String)>> = None;
        let mut notes = Vec::new();
        if a.marks == Some(true) {
            match &target {
                Some(t) => {
                    let (marks, total) = self.marks_for(ctx, t, plan.origin, area, &img)?;
                    crate::marks::draw(&mut img, &marks);
                    mark_lines = crate::marks::lines(&marks);
                    mark_map = Some(marks.iter().map(|m| (m.n, m.element.clone())).collect());
                    if total > marks.len() {
                        notes.push(format!(
                            "Note: {} more interactive elements are not marked (at most {} per image); zoom into a region with marks:true to number them, or use {TOOL_PREFIX}find.",
                            total - marks.len(),
                            crate::marks::MAX_MARKS
                        ));
                    }
                }
                None => notes.push(
                    "Note: marks are drawn on window screenshots only; this one has none."
                        .to_string(),
                ),
            }
        }
        let enc = match plan.kind {
            FrameKind::Window => Encoding::Png,
            FrameKind::Display => Encoding::Jpeg(JPEG_QUALITY),
        };
        let (bytes, enc) = match self.platform.encode(&img, enc) {
            Ok(b) => (b, enc),
            Err(_) if enc != Encoding::Png => (
                self.platform.encode(&img, Encoding::Png).map_err(|e| {
                    err(
                        ErrorCode::Internal,
                        format!("the image could not be encoded: {e}."),
                    )
                })?,
                Encoding::Png,
            ),
            Err(e) => {
                return Err(err(
                    ErrorCode::Internal,
                    format!("the image could not be encoded: {e}."),
                ));
            }
        };
        let id = self.with_session(&ctx.session, |s| {
            s.frames.add(Frame {
                id: 0,
                target: plan.target,
                origin: plan.origin,
                size: plan.size,
                display: plan.display,
                factor,
            })
        });
        if let Some(map) = mark_map {
            self.with_session(&ctx.session, |s| s.marks = Some((id, map)));
        }
        let always = matches!(plan.kind, FrameKind::Display) || a.scale.is_some_and(|s| s < 1.0);
        let mut lines = vec![result_line(
            region,
            id,
            &plan.what,
            plan.kind,
            plan.size,
            (img.width, img.height),
            factor,
            always,
        )];
        if !mark_lines.is_empty() {
            lines.push(format!(
                "Marks (press one by its ref with {TOOL_PREFIX}press):"
            ));
            lines.extend(mark_lines);
        } else if a.marks == Some(true) && target.is_some() {
            lines.push("Marks: no interactive element is visible in this window.".into());
        }
        if a.save_to_disk == Some(true) {
            match self.save_shot(ctx, id, enc, &bytes) {
                Ok(p) => lines.push(format!("Saved to {}", p.display())),
                Err(e) => notes.push(format!("Note: the image was not saved: {e}.")),
            }
        }
        lines.extend(notes);
        let shot = AuditShot {
            bytes: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        };
        Ok(Shown {
            done: Done {
                text: lines.join("\n"),
                audit: AuditFacts {
                    target: plan.audit,
                    route: Some(if zoom { "zoom" } else { "screenshot" }.into()),
                    screenshot: Some(shot),
                    ..AuditFacts::default()
                },
            },
            images: vec![ImageBlock {
                mime_type: enc.mime().into(),
                data: base64(&bytes),
            }],
        })
    }

    fn window_plan(&self, t: &Target<B::El>, displays: &[Display]) -> Res<Plan> {
        let Some(id) = t.win.cg else {
            return Err(err(
                ErrorCode::WindowNotFound,
                format!(
                    "{} has no window id to capture; call {TOOL_PREFIX}context and name a window w<id>.",
                    t.win.label()
                ),
            )
            .with_target(Some(t.audit())));
        };
        let cg = self.platform.windows().into_iter().find(|w| w.id == id);
        let frame = t
            .win
            .frame
            .or(cg.map(|c| c.bounds))
            .filter(|f| !f.is_empty())
            .ok_or_else(|| {
                err(
                    ErrorCode::WindowNotFound,
                    format!("{} has no size to capture.", t.win.label()),
                )
            })?;
        Ok(Plan {
            target: FrameTarget::Window {
                app: t.app.key,
                window: id,
            },
            what: format!("w{id} {} ({})", quoted(&t.win.title, 80), t.app.name),
            kind: FrameKind::Window,
            origin: (frame.x, frame.y),
            size: (frame.w, frame.h),
            display: display_of_rect(displays, frame).map(|d| d.id),
            audit: Some(t.audit()),
        })
    }

    fn display_plan(&self, d: &Display) -> Plan {
        Plan {
            target: FrameTarget::Display { id: d.id },
            what: format!("{}{}", display_ref(d), if d.main { " (main)" } else { "" }),
            kind: FrameKind::Display,
            origin: (d.frame.x, d.frame.y),
            size: (d.frame.w, d.frame.h),
            display: Some(d.id),
            audit: None,
        }
    }

    /// What a display capture leaves out (DESIGN 9.1): Familiar's own
    /// process and every refused app (pids), and their windows plus any
    /// refused System Settings pane window (window ids).
    pub(crate) fn capture_exclusions(&self) -> (Vec<i32>, Vec<u32>) {
        let mut pids = vec![std::process::id() as i32];
        let mut settings = Vec::new();
        for app in self.apps() {
            if self.app_refusal(&app).is_some() {
                pids.push(app.key.pid);
            } else if app.is_system_settings() {
                settings.push(app);
            }
        }
        let cg = self.platform.windows();
        let mut wins: Vec<u32> = cg
            .iter()
            .filter(|w| pids.contains(&w.pid))
            .map(|w| w.id)
            .collect();
        // A System Settings window on a refused pane: its window alone.
        // This fails closed: without Accessibility, or when its windows or
        // the pane a window shows cannot be read, every System Settings
        // window is left out.
        for app in settings {
            let ws = if self.backend.trusted() {
                self.windows_plain(&app).ok()
            } else {
                None
            };
            let Some(ws) = ws else {
                pids.push(app.key.pid);
                wins.extend(cg.iter().filter(|w| w.pid == app.key.pid).map(|w| w.id));
                continue;
            };
            // Windows shown as known-harmless panes; every other window of
            // the app (refused, unreadable, or not matched to accessibility)
            // is left out.
            let mut harmless = Vec::new();
            for w in ws {
                let Some(id) = w.cg else { continue };
                let pane = self.settings_pane(&app, &w.el);
                if pane.is_none() {
                    continue;
                }
                let mut ident = app.identity();
                ident.window_title = Some(w.title.clone()).filter(|t| !t.is_empty());
                ident.settings_pane = pane;
                if self.refusals.check(&ident).is_none() {
                    harmless.push(id);
                }
            }
            wins.extend(
                cg.iter()
                    .filter(|w| w.pid == app.key.pid && !harmless.contains(&w.id))
                    .map(|w| w.id),
            );
        }
        pids.sort_unstable();
        pids.dedup();
        wins.sort_unstable();
        wins.dedup();
        (pids, wins)
    }

    fn save_shot(
        &self,
        ctx: &CallContext,
        id: u64,
        enc: Encoding,
        bytes: &[u8],
    ) -> Result<PathBuf, String> {
        let root = self
            .cfg
            .shots_dir
            .clone()
            .or_else(shots_root)
            .ok_or_else(|| "no folder for screenshots is set".to_string())?;
        let dir = root.join(ctx.session.as_str());
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!("s{id}.{}", enc.extension()));
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_base64_match_known_values() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn factors_read_short() {
        assert_eq!(factor_text(1800.0 / 1568.0), "1.148");
        assert_eq!(factor_text(0.5), "0.5");
        assert_eq!(factor_text(2.0), "2");
    }

    #[test]
    fn the_cap_and_zoom_limit_pixels_per_point() {
        assert_eq!(px_per_pt(900.0, 1.0, 1.0), 1.0);
        assert!((px_per_pt(1800.0, 1.0, 1.0) - 1568.0 / 1800.0).abs() < 1e-9);
        assert_eq!(px_per_pt(200.0, 2.0, 1.0), 2.0);
        assert_eq!(px_per_pt(900.0, 1.0, 0.5), 0.5);
    }
}
