//! Set-of-marks (DESIGN 9.1 `marks: true`): every interactive element
//! visible in a window screenshot gets a number, an outline and the number
//! drawn on the returned copy (never on the screen), and the result lists
//! `[n] = m17 button "Save"` under the image, so a vision step lands on a
//! ref that `mac_press` accepts, not on a coordinate.
//!
//! Drawing is pure Rust on RGBA (outlines and a small bitmap digit font),
//! so it runs the same on the fakes (DECISIONS provisional "M3 and M4 build
//! packages" item 2).

use fm_ax_api::capture::Image;
use fm_ax_api::{AxBackend, Clock, Platform, Rect};
use fm_proto::handler::CallContext;

use crate::target::Target;
use crate::walk::{intersects, overlap};
use crate::{Engine, Res};

/// At most this many marks per image (two digits).
pub(crate) const MAX_MARKS: usize = 99;

/// The outline colour.
const INK: [u8; 4] = [230, 0, 160, 255];
/// The digits' colours: white on the outline colour.
const PAPER: [u8; 4] = [255, 255, 255, 255];

/// One numbered element.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Mark {
    pub n: usize,
    /// `m17`.
    pub element: String,
    /// `button "Save"`.
    pub label: String,
    /// Where it is in the image, in pixels.
    pub px: Rect,
}

/// `[1] = m17 button "Save"`, one line per mark.
pub(crate) fn lines(marks: &[Mark]) -> Vec<String> {
    marks
        .iter()
        .map(|m| format!("[{}] = {} {}", m.n, m.element, m.label))
        .collect()
}

/// 3 x 5 bitmaps of the digits 0 to 9, one row per entry, high bit left.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Font pixels per bitmap cell.
const CELL: i64 = 2;

fn fill(img: &mut Image, x: i64, y: i64, w: i64, h: i64, c: [u8; 4]) {
    for yy in y..y + h {
        for xx in x..x + w {
            img.set_pixel(xx, yy, c);
        }
    }
}

/// Draws `n` with its top-left at `x`, `y`: white digits on a box of the
/// outline colour, so they read on light and dark windows.
fn number(img: &mut Image, x: i64, y: i64, n: usize) {
    let text = n.to_string();
    let w = text.len() as i64 * 4 * CELL + CELL;
    let h = 5 * CELL + 2 * CELL;
    fill(img, x, y, w, h, INK);
    for (i, ch) in text.bytes().enumerate() {
        let d = DIGITS[(ch - b'0') as usize];
        let ox = x + CELL + i as i64 * 4 * CELL;
        for (row, bits) in d.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) != 0 {
                    fill(
                        img,
                        ox + col * CELL,
                        y + CELL + row as i64 * CELL,
                        CELL,
                        CELL,
                        PAPER,
                    );
                }
            }
        }
    }
}

/// Two frames within a point of each other on every edge.
fn same_place(a: &Rect, b: &Rect) -> bool {
    (a.x - b.x).abs() <= 1.0
        && (a.y - b.y).abs() <= 1.0
        && (a.w - b.w).abs() <= 1.0
        && (a.h - b.h).abs() <= 1.0
}

/// Where a mark's number goes: its element's top-left corner when no
/// number drawn before covers it, else the first free spot among the
/// other corners and steps to the right along the top edge (a row and its
/// first cell share a corner). Always inside the image.
fn label_spot(
    img: &Image,
    m: &Mark,
    tw: i64,
    th: i64,
    taken: &[(i64, i64, i64, i64)],
) -> (i64, i64) {
    let x0 = m.px.x.round() as i64;
    let y0 = m.px.y.round() as i64;
    let x1 = (m.px.x + m.px.w).round() as i64;
    let y1 = (m.px.y + m.px.h).round() as i64;
    let clamp = |x: i64, y: i64| {
        (
            x.clamp(0, (img.width as i64 - tw).max(0)),
            y.clamp(0, (img.height as i64 - th).max(0)),
        )
    };
    let free = |(x, y): (i64, i64)| {
        !taken
            .iter()
            .any(|&(ax, ay, aw, ah)| x < ax + aw && ax < x + tw && y < ay + ah && ay < y + th)
    };
    let mut tries = vec![clamp(x0, y0)];
    for k in 1..=6 {
        tries.push(clamp(x0 + k * (tw + 1), y0));
    }
    tries.push(clamp(x1 - tw, y0));
    tries.push(clamp(x0, y1 - th));
    tries.push(clamp(x1 - tw, y1 - th));
    tries.push(clamp(x0, y0 - th));
    tries.iter().copied().find(|p| free(*p)).unwrap_or(tries[0])
}

/// Draws every mark: a 2 px outline and its number at the top-left corner
/// (inside the image when the corner is near an edge), moved along when
/// an earlier number already sits there.
pub(crate) fn draw(img: &mut Image, marks: &[Mark]) {
    let mut taken: Vec<(i64, i64, i64, i64)> = Vec::new();
    for m in marks {
        let x0 = m.px.x.round() as i64;
        let y0 = m.px.y.round() as i64;
        let x1 = (m.px.x + m.px.w).round() as i64 - 1;
        let y1 = (m.px.y + m.px.h).round() as i64 - 1;
        for t in 0..2 {
            for x in x0..=x1 {
                img.set_pixel(x, y0 + t, INK);
                img.set_pixel(x, y1 - t, INK);
            }
            for y in y0..=y1 {
                img.set_pixel(x0 + t, y, INK);
                img.set_pixel(x1 - t, y, INK);
            }
        }
        let tw = m.n.to_string().len() as i64 * 4 * CELL + CELL;
        let th = 7 * CELL;
        let (nx, ny) = label_spot(img, m, tw, th, &taken);
        taken.push((nx, ny, tw, th));
        number(img, nx, ny, m.n);
    }
}

impl<B: AxBackend, P: Platform, C: Clock> Engine<B, P, C> {
    /// The marks for a screenshot of `t`: the window's frame starts at
    /// `origin` (global points), the image shows `area` of it (frame
    /// points; a zoom shows part) at the image's size. Also how many
    /// elements could have been marked: past [`MAX_MARKS`] the rest get
    /// none, and the result says so.
    pub(crate) fn marks_for(
        &self,
        ctx: &CallContext,
        t: &Target<B::El>,
        origin: (f64, f64),
        area: Rect,
        img: &Image,
    ) -> Res<(Vec<Mark>, usize)> {
        let snap = self
            .snap(t)
            .map_err(|e| crate::Fail::from(e).with_target(Some(t.audit())))?;
        let Some(root) = &snap.root else {
            return Ok((Vec::new(), 0));
        };
        let sx = img.width as f64 / area.w.max(1.0);
        let sy = img.height as f64 / area.h.max(1.0);
        let mut found = Vec::new();
        root.visit(&mut |n, depth| {
            if depth == 0 || n.offscreen || n.disabled {
                return;
            }
            let interactive = n.row.is_some()
                || crate::roles::has_meaningful_action(&n.actions)
                || crate::roles::is_control_role(&n.ax_role);
            let Some(f) = n.frame.filter(|f| !f.is_empty()) else {
                return;
            };
            if !interactive {
                return;
            }
            // Only the part inside the scroll areas above it shows: an
            // element scrolled out of view gets no mark, even when its
            // frame is still inside the window (over a toolbar).
            let f = match n.clip {
                Some(c) if !intersects(&f, &c) => return,
                Some(c) => overlap(&f, &c),
                None => f,
            };
            if f.is_empty() {
                return;
            }
            let local = Rect::new(f.x - origin.0, f.y - origin.1, f.w, f.h);
            if !intersects(&local, &area) {
                return;
            }
            let vis = overlap(&local, &area);
            // A label inside a marked element with the same frame (a row
            // and its first cell, a group and its only button) adds a
            // number the image cannot show apart: the outer one stays.
            if found.iter().any(|(_, v)| same_place(v, &vis)) {
                return;
            }
            found.push((n, vis));
        });
        let total = found.len();
        let mut marks = Vec::new();
        for (n, vis) in found.into_iter().take(MAX_MARKS) {
            let element = self.label_for(ctx, t, n);
            marks.push(Mark {
                n: marks.len() + 1,
                element,
                label: n.label(),
                px: Rect::new(
                    (vis.x - area.x) * sx,
                    (vis.y - area.y) * sy,
                    vis.w * sx,
                    vis.h * sy,
                ),
            });
        }
        Ok((marks, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_on_a_shared_corner_moves_along() {
        let mut img = Image::filled(200, 60, [0, 0, 0, 255]);
        let row = Mark {
            n: 1,
            element: "m1".into(),
            label: "row".into(),
            px: Rect::new(10.0, 10.0, 180.0, 40.0),
        };
        let cell = Mark {
            n: 2,
            element: "m2".into(),
            label: "cell".into(),
            px: Rect::new(11.0, 10.0, 60.0, 40.0),
        };
        draw(&mut img, &[row.clone(), cell.clone()]);
        let tw = 4 * CELL + CELL;
        let th = 7 * CELL;
        let first = label_spot(&img, &row, tw, th, &[]);
        let second = label_spot(&img, &cell, tw, th, &[(first.0, first.1, tw, th)]);
        assert_eq!(first, (10, 10));
        assert!(
            second.0 >= first.0 + tw || second.1 >= first.1 + th,
            "{second:?} overlaps {first:?}"
        );
        assert!(same_place(
            &Rect::new(0.0, 0.0, 10.0, 10.0),
            &Rect::new(0.5, 0.0, 10.0, 10.4)
        ));
        assert!(!same_place(
            &Rect::new(0.0, 0.0, 10.0, 10.0),
            &Rect::new(0.0, 0.0, 30.0, 10.0)
        ));
    }

    #[test]
    fn outlines_and_numbers_land_on_the_copy() {
        let mut img = Image::filled(60, 40, [0, 0, 0, 255]);
        let m = Mark {
            n: 12,
            element: "m3".into(),
            label: "button \"OK\"".into(),
            px: Rect::new(20.0, 10.0, 30.0, 20.0),
        };
        draw(&mut img, std::slice::from_ref(&m));
        // The outline's bottom-right corner, and the number box.
        assert_eq!(img.pixel(49, 29), Some(INK));
        assert_eq!(img.pixel(20, 10), Some(INK));
        // Inside the element, away from the number, nothing changed.
        assert_eq!(img.pixel(40, 25), Some([0, 0, 0, 255]));
        // Some digit pixel is white.
        assert!((20..40).any(|x| (10..24).any(|y| img.pixel(x, y) == Some(PAPER))));
        assert_eq!(lines(&[m]), vec!["[12] = m3 button \"OK\"".to_string()]);
    }
}
