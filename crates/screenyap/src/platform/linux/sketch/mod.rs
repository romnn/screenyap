//! What a take's overlay shows, whoever puts it on the screen: the drawings, the one in progress,
//! the recording pill, and which areas of them have to be painted again.
//!
//! Coordinates are the overlay's, and `scale` is how many of its units make one logical pixel.
//! The X11 overlay's unit is a pixel of the screen, and the layer shell's a logical pixel.

mod ink;
mod pill;

use tiny_skia::{Pixmap, Transform};

use crate::clock::MonotonicTime;
use crate::drawing::stroke::Stroke;
use crate::drawing::{FinishedDrawing, Shape, Tool};
use crate::geometry::{Point, Rect};
pub use pill::Pill;

/// An area to record dragged smaller than this many of the overlay's units on a side counts as a
/// click, which the selection ignores.
pub const MIN_AREA_SIDE: f64 = 8.0;

/// The drawings and the pill of one take.
pub struct Sketch {
    scale: f64,
    strokes: Vec<Stroke>,
    /// What the primary button does from its press to its release.
    gesture: Option<Gesture>,
    /// Whether ink was cleared or erased since the last finished drawing.
    ink_removed: bool,
    pill: Option<Pill>,
    /// Areas to paint again.
    damage: Vec<Rect>,
}

enum Gesture {
    Ink(Stroke),
    Erase { last: Point },
}

impl Sketch {
    pub fn new(scale: f64, pill: Option<Pill>) -> Self {
        Self {
            scale,
            strokes: Vec::new(),
            gesture: None,
            ink_removed: false,
            damage: pill.iter().map(Pill::bounds).collect(),
            pill,
        }
    }

    /// Starts what `tool` does at `at`, in place of a gesture whose release never came.
    pub fn press(&mut self, tool: Tool, at: Point, now: MonotonicTime) {
        self.discard();
        let shape = match tool {
            Tool::Pen => Shape::Pen,
            Tool::Rectangle => Shape::Rectangle,
            Tool::Eraser => {
                self.gesture = Some(Gesture::Erase { last: at });
                self.erase(at, at);
                return;
            }
        };
        self.gesture = Some(Gesture::Ink(Stroke::new(shape, at, now)));
        self.damage
            .push(Rect::spanning(at, at).grown(ink::reach(self.scale)));
    }

    /// Takes the gesture in progress along where the pointer went.
    pub fn follow(&mut self, path: &[Point]) {
        let Some(&end) = path.last() else {
            return;
        };
        match &mut self.gesture {
            Some(Gesture::Ink(stroke)) => {
                let reach = ink::reach(self.scale);
                let changed = stroke.extend(path);
                self.damage
                    .extend(changed.into_iter().map(|changed| changed.grown(reach)));
            }
            Some(Gesture::Erase { last }) => {
                let mut from = std::mem::replace(last, end);
                for &to in path {
                    self.erase(from, to);
                    from = to;
                }
            }
            None => {}
        }
    }

    /// Goes on with a stroke in progress as if it had been `tool`'s from its press; an erase ends,
    /// since what it took is gone.
    pub fn grow(&mut self, tool: Tool) {
        let Some(Gesture::Ink(stroke)) = &mut self.gesture else {
            self.gesture = None;
            return;
        };
        let reach = ink::reach(self.scale);
        self.damage.push(stroke.bounds().grown(reach));
        let shape = match tool {
            Tool::Pen => Shape::Pen,
            Tool::Rectangle => Shape::Rectangle,
            Tool::Eraser => {
                let last = stroke.end();
                self.gesture = Some(Gesture::Erase { last });
                self.erase(last, last);
                return;
            }
        };
        stroke.reshape(shape);
        // The pointer's path can lead outside the rectangle between its ends.
        self.damage.push(stroke.bounds().grown(reach));
    }

    /// Ends the gesture in progress and returns the drawing it made, if one was meant.
    pub fn finish(&mut self, now: MonotonicTime) -> Option<FinishedDrawing> {
        let Gesture::Ink(stroke) = self.gesture.take()? else {
            return None;
        };
        if stroke.is_accidental(self.scale) {
            self.damage
                .push(stroke.bounds().grown(ink::reach(self.scale)));
            return None;
        }
        let after_removal = std::mem::take(&mut self.ink_removed);
        let drawing = stroke.finish(now, self.scale, after_removal);
        self.strokes.push(stroke);
        Some(drawing)
    }

    /// Ends the stroke in progress without a drawing, and returns its bounds without the width of
    /// the ink.
    pub fn discard(&mut self) -> Option<Rect> {
        let Gesture::Ink(stroke) = self.gesture.take()? else {
            return None;
        };
        let bounds = stroke.bounds();
        self.damage.push(bounds.grown(ink::reach(self.scale)));
        Some(bounds)
    }

    /// Forgets every drawing, one in progress too; the caller blanks the overlay, so only the pill
    /// is left to paint.
    pub fn clear(&mut self) {
        self.gesture = None;
        self.strokes.clear();
        self.ink_removed = true;
        self.damage = self.pill.iter().map(Pill::bounds).collect();
    }

    /// Removes every drawing the eraser touches on its way from `from` to `to`.
    fn erase(&mut self, from: Point, to: Point) {
        let (scale, reach) = (self.scale, ink::reach(self.scale));
        let (damage, ink_removed) = (&mut self.damage, &mut self.ink_removed);
        self.strokes.retain(|stroke| {
            let touched = stroke.touched_by(from, to, scale);
            if touched {
                *ink_removed = true;
                damage.push(stroke.bounds().grown(reach));
            }
            !touched
        });
    }

    /// Updates the time on the pill.
    pub fn tick(&mut self) {
        self.damage.extend(self.pill.as_mut().and_then(Pill::tick));
    }

    /// Stops the pill's clock while the recording is cut, or lets it go on.
    pub fn set_paused(&mut self, paused: bool) {
        if let Some(pill) = &mut self.pill {
            pill.set_paused(paused);
        }
    }

    /// Removes the pill and leaves the drawings.
    pub fn hide_pill(&mut self) {
        self.damage
            .extend(self.pill.take().as_ref().map(Pill::bounds));
    }

    /// Has everything that shows in `area` painted again, after the overlay lost it.
    pub fn repaint(&mut self, area: Rect) {
        let shown: Vec<Rect> = self
            .shown()
            .filter_map(|bounds| bounds.intersect(&area))
            .collect();
        self.damage.extend(shown);
    }

    /// Whether there is anything to paint again.
    pub fn is_damaged(&self) -> bool {
        !self.damage.is_empty()
    }

    /// The areas to paint again, which are then considered painted.
    pub fn take_damage(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.damage)
    }

    /// Paints what shows in `area` onto `pixmap`, whose pixels `to_pixels` leads to.
    pub fn paint(&self, area: Rect, pixmap: &mut Pixmap, to_pixels: Transform) {
        // The pill goes under the drawings, so a stroke across it stays on top.
        if let Some(pill) = &self.pill
            && pill.bounds().intersect(&area).is_some()
        {
            pill.render(pixmap, to_pixels);
        }
        let reach = ink::reach(self.scale);
        for stroke in self.drawings() {
            if stroke.bounds().grown(reach).intersect(&area).is_some() {
                ink::render(stroke, pixmap, self.scale, to_pixels);
            }
        }
    }

    /// Every drawing, the one in progress last.
    fn drawings(&self) -> impl Iterator<Item = &Stroke> {
        let in_progress = match &self.gesture {
            Some(Gesture::Ink(stroke)) => Some(stroke),
            _ => None,
        };
        self.strokes.iter().chain(in_progress)
    }

    /// The areas the drawings and the pill cover.
    pub fn shown(&self) -> impl Iterator<Item = Rect> {
        let reach = ink::reach(self.scale);
        self.drawings()
            .map(move |stroke| stroke.bounds().grown(reach))
            .chain(self.pill.as_ref().map(Pill::bounds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    /// The release of a drag can stay away, when the screen is locked during it for one.
    /// The next press then removes its ink, which nothing else would.
    #[test]
    fn a_press_removes_a_stroke_whose_release_never_came() {
        let now = MonotonicTime::from_nanos(0);
        let mut sketch = Sketch::new(1.0, None);
        sketch.press(Tool::Rectangle, point(100.0, 100.0), now);
        sketch.follow(&[point(300.0, 200.0)]);
        sketch.take_damage();

        sketch.press(Tool::Rectangle, point(500.0, 500.0), now);
        let abandoned = Rect::spanning(point(100.0, 100.0), point(300.0, 200.0));
        let repainted = sketch.take_damage();
        assert!(
            repainted
                .iter()
                .any(|area| area.intersect(&abandoned) == Some(abandoned)),
            "{repainted:?}"
        );
        assert!(
            sketch
                .shown()
                .all(|shown| shown.intersect(&abandoned).is_none())
        );
    }
}
