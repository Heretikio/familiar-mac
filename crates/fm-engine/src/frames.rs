//! Screenshot frames (DESIGN 9.2): each session numbers its screenshots
//! `s1`, `s2`, ... and keeps, per screenshot, what a later coordinate needs:
//! the target, the window's origin and size at capture (or the display), and
//! the factor between image pixels and points. A coordinate refers to the
//! latest screenshot of its target, or to the one `screenshot_id` names.

use crate::geometry::Point;
use crate::refs::AppKey;

/// What a screenshot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FrameTarget {
    /// One window: its app and `CgWindow::id`.
    Window { app: AppKey, window: u32 },
    /// One display, by id.
    Display { id: u32 },
}

/// One screenshot's frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Frame {
    /// The `s<n>` number.
    pub id: u64,
    pub target: FrameTarget,
    /// The frame's top-left in global top-left points at capture.
    pub origin: Point,
    /// The frame's size in points (the window or display, not a zoom
    /// region: a zoom keeps its window's frame).
    pub size: Point,
    /// The display the frame was on (a window's: the display holding most
    /// of it).
    pub display: Option<u32>,
    /// Points per image pixel (1.148 for a 1800 pt window shown 1568 px
    /// wide).
    pub factor: f64,
}

/// How many frames a session keeps; older ones answer as unknown.
pub(crate) const KEEP: usize = 50;

/// A session's screenshot frames.
#[derive(Debug, Default)]
pub(crate) struct Frames {
    last: u64,
    list: Vec<Frame>,
}

impl Frames {
    /// Keeps a frame (its `id` is set here) and returns its number.
    pub fn add(&mut self, mut f: Frame) -> u64 {
        self.last += 1;
        f.id = self.last;
        self.list.push(f);
        if self.list.len() > KEEP {
            let cut = self.list.len() - KEEP;
            self.list.drain(..cut);
        }
        self.last
    }

    /// The frame `s<id>`, when this session still has it.
    pub fn get(&self, id: u64) -> Option<&Frame> {
        self.list.iter().find(|f| f.id == id)
    }

    /// Whether `s<id>` was ever given out in this session.
    pub fn issued(&self, id: u64) -> bool {
        id >= 1 && id <= self.last
    }

    /// The latest frame of `target`.
    pub fn latest_of(&self, target: &FrameTarget) -> Option<&Frame> {
        self.list.iter().rev().find(|f| &f.target == target)
    }

    /// The latest frame of a window by its id, whatever its app.
    pub fn latest_of_window(&self, window: u32) -> Option<&Frame> {
        self.list
            .iter()
            .rev()
            .find(|f| matches!(f.target, FrameTarget::Window { window: w, .. } if w == window))
    }

    /// The session's latest frame of any target.
    pub fn latest(&self) -> Option<&Frame> {
        self.list.last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(t: FrameTarget) -> Frame {
        Frame {
            id: 0,
            target: t,
            origin: (0.0, 0.0),
            size: (10.0, 10.0),
            display: None,
            factor: 1.0,
        }
    }

    #[test]
    fn numbers_count_up_and_old_frames_go() {
        let mut f = Frames::default();
        let d = FrameTarget::Display { id: 1 };
        for i in 1..=(KEEP as u64 + 2) {
            assert_eq!(f.add(frame(d)), i);
        }
        assert!(f.get(1).is_none());
        assert!(f.issued(1));
        assert!(f.get(KEEP as u64 + 2).is_some());
        assert_eq!(f.latest_of(&d).unwrap().id, KEEP as u64 + 2);
    }
}
