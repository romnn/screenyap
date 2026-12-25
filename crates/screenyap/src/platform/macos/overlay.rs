//! The overlay: one borderless, non-activating panel over the recorded display that never takes
//! input and paints what the event tap routes to it.
//!
//! Every function here runs on the main thread, which owns the panel; the tap reaches it through
//! the main queue, so pointer events arrive in the order the user made them.
//! Each stroke is two Core Animation shape layers, its translucent black halo under its ink,
//! drawn as `Stroke::render` draws them on Linux.

use std::cell::RefCell;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSPanel, NSStatusWindowLevel, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGColor, CGMutablePath};
use objc2_quartz_core::{CALayer, CAShapeLayer, kCALineCapRound, kCALineJoinRound};
use tokio::sync::{mpsc, oneshot};

use super::displays::{self, Display};
use crate::clock::MonotonicTime;
use crate::drawing::stroke::{HALO, HALO_ALPHA, Stroke};
use crate::drawing::{FinishedDrawing, INK, Shape, Tool};
use crate::geometry::{Point, Rect};

/// Overlay points per point: on macOS the overlay works in global points.
const SCALE: f64 = 1.0;

/// The smallest side a dragged-out area needs, in points, to count as meant.
const MIN_AREA_SIDE: f64 = 8.0;

/// How dark the screen dims while an area is dragged out.
const DIM_ALPHA: CGFloat = 0.3;

/// The width of a dragged-out area's outline, in points.
const OUTLINE_WIDTH: CGFloat = 3.0;

/// A pointer event the tap routed to the overlay, in global coordinates.
#[derive(Debug, Clone, Copy)]
pub enum Pointer {
    /// A drawing tool's button went down.
    Press {
        at: Point,
        tool: Tool,
        time: MonotonicTime,
    },
    /// The button moved while down.
    Drag { at: Point },
    /// The button came up.
    Release { at: Point, time: MonotonicTime },
    /// A key added to the chord made it this tool's, and with it a stroke in progress.
    Grow { tool: Tool },
    /// The chord changed otherwise or the take stopped, which ends a stroke in progress.
    Finish { time: MonotonicTime },
    /// A right-click: every drawing goes.
    Clear,
    /// An area selection's button went down.
    SelectFrom { at: Point },
    /// An area selection's button moved or came up.
    SelectTo { at: Point },
    /// An area selection's button came up after its last move.
    Select,
    /// A right-click during an area selection.
    CancelSelection,
}

/// The panel and what it shows, between a take's start and stop or during a selection.
struct Overlay {
    panel: Retained<NSPanel>,
    /// The layer this show draws on, under the panel's own.
    canvas: Retained<CALayer>,
    display: Display,
    mode: Mode,
}

enum Mode {
    Drawing {
        strokes: Vec<Drawn>,
        /// Whether ink was cleared or erased since the last finished drawing.
        ink_removed: bool,
        drag: Option<Drag>,
        drawings: mpsc::UnboundedSender<FinishedDrawing>,
    },
    Selecting {
        from: Option<Point>,
        to: Point,
        outline: Retained<CAShapeLayer>,
        reply: Option<oneshot::Sender<Option<Rect>>>,
    },
}

enum Drag {
    Ink(Drawn),
    Erase { last: Point },
}

/// A stroke and the layers that show it.
struct Drawn {
    stroke: Stroke,
    halo: Retained<CAShapeLayer>,
    ink: Retained<CAShapeLayer>,
}

thread_local! {
    /// The overlay, which only the main thread touches.
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

/// Shows the overlay over `display` for a take, with finished drawings going to `drawings`;
/// false when it could not be shown.
pub fn begin(
    main: MainThreadMarker,
    display: Display,
    drawings: mpsc::UnboundedSender<FinishedDrawing>,
) -> bool {
    show(
        main,
        display,
        Mode::Drawing {
            strokes: Vec::new(),
            ink_removed: false,
            drag: None,
            drawings,
        },
        None,
    )
}

/// Dims `display` and lets the user drag out an area, which `reply` gets, or `None` on cancel;
/// false when it could not be shown.
pub fn select(
    main: MainThreadMarker,
    display: Display,
    reply: oneshot::Sender<Option<Rect>>,
) -> bool {
    let outline = shape_layer();
    outline.setStrokeColor(Some(&ink_color()));
    outline.setLineWidth(OUTLINE_WIDTH);
    show(
        main,
        display,
        Mode::Selecting {
            from: None,
            to: Point { x: 0.0, y: 0.0 },
            outline,
            reply: Some(reply),
        },
        Some(DIM_ALPHA),
    )
}

/// Hides the overlay and forgets every drawing.
pub fn end() {
    let Some(overlay) = OVERLAY.with_borrow_mut(Option::take) else {
        return;
    };
    overlay.panel.orderOut(None);
    overlay.panel.close();
    overlay.canvas.removeFromSuperlayer();
    if let Mode::Selecting {
        reply: Some(reply), ..
    } = overlay.mode
        && reply.send(None).is_err()
    {
        tracing::debug!("nobody waited for the area");
    }
}

/// Hides a take's panel, drawings included, without forgetting them, or shows it again.
pub fn set_hidden(hidden: bool) {
    OVERLAY.with_borrow(|overlay| {
        if let Some(overlay) = overlay
            .as_ref()
            .filter(|overlay| matches!(overlay.mode, Mode::Drawing { .. }))
        {
            if hidden {
                overlay.panel.orderOut(None);
            } else {
                overlay.panel.orderFrontRegardless();
            }
        }
    });
}

/// The display a take's panel covers, or `None` without a take's overlay.
pub fn shown_display() -> Option<Rect> {
    OVERLAY.with_borrow(|overlay| {
        overlay
            .as_ref()
            .filter(|overlay| matches!(overlay.mode, Mode::Drawing { .. }))
            .map(|overlay| overlay.display.bounds)
    })
}

/// Handles a pointer event the tap routed here.
pub fn handle(pointer: Pointer) {
    let done = OVERLAY.with_borrow_mut(|overlay| {
        overlay
            .as_mut()
            .is_some_and(|overlay| overlay.handle(pointer))
    });
    // A selection is over once its area is chosen or cancelled.
    if done {
        end();
    }
}

/// Shows a new panel over `display` in `mode`, replacing any overlay shown before; false when
/// the panel has no layer to draw on.
fn show(main: MainThreadMarker, display: Display, mode: Mode, dim: Option<CGFloat>) -> bool {
    end();
    let panel = make_panel(main);
    panel.setFrame_display(displays::to_appkit(display.bounds), true);
    let background = match dim {
        Some(alpha) => NSColor::colorWithWhite_alpha(0.0, alpha),
        None => NSColor::clearColor(),
    };
    panel.setBackgroundColor(Some(&background));
    let Some(root) = panel.contentView().and_then(|view| {
        view.setWantsLayer(true);
        view.layer()
    }) else {
        tracing::warn!("the overlay's view has no layer");
        return false;
    };
    // AppKit owns the view's own layer, so each show draws on a fresh layer of its own, which
    // `end` removes with everything on it.
    let canvas = CALayer::new();
    canvas.setFrame(CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(display.bounds.width, display.bounds.height),
    ));
    // Its sublayers then use the same top-left origin as global coordinates.
    canvas.setGeometryFlipped(true);
    root.addSublayer(&canvas);
    if let Mode::Selecting { outline, .. } = &mode {
        canvas.addSublayer(outline);
    }
    panel.orderFrontRegardless();
    OVERLAY.with_borrow_mut(|overlay| {
        *overlay = Some(Overlay {
            panel,
            canvas,
            display,
            mode,
        });
    });
    true
}

#[expect(
    unsafe_code,
    reason = "turning off a window's release on close is a call objc2 marks unsafe"
)]
fn make_panel(main: MainThreadMarker) -> Retained<NSPanel> {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        main.alloc::<NSPanel>(),
        CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(1.0, 1.0)),
        style,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: the overlay owns the panel through its reference, so closing it must not release
    // it as well.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setIgnoresMouseEvents(true);
    panel.setOpaque(false);
    panel.setHasShadow(false);
    panel.setHidesOnDeactivate(false);
    // Above app windows, below menus; on every space, over fullscreen windows too.
    panel.setLevel(NSStatusWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    panel
}

impl Overlay {
    /// Handles `pointer`; true when the overlay is done, as after a selection.
    fn handle(&mut self, pointer: Pointer) -> bool {
        let origin = Point {
            x: self.display.bounds.x,
            y: self.display.bounds.y,
        };
        match (&mut self.mode, pointer) {
            (Mode::Drawing { drag, .. }, Pointer::Press { at, tool, time }) => {
                *drag = Some(match tool {
                    Tool::Pen => Drag::Ink(Drawn::new(&self.canvas, Shape::Pen, at, time, origin)),
                    Tool::Rectangle => {
                        Drag::Ink(Drawn::new(&self.canvas, Shape::Rectangle, at, time, origin))
                    }
                    Tool::Eraser => Drag::Erase { last: at },
                });
                if tool == Tool::Eraser {
                    self.erase(at, at);
                }
            }
            (
                Mode::Drawing {
                    drag: Some(Drag::Ink(drawn)),
                    ..
                },
                Pointer::Drag { at },
            ) => {
                drawn.stroke.extend(&[at]);
                drawn.update(origin);
            }
            (
                Mode::Drawing {
                    drag: Some(Drag::Erase { last }),
                    ..
                },
                Pointer::Drag { at },
            ) => {
                let from = std::mem::replace(last, at);
                self.erase(from, at);
            }
            (Mode::Drawing { .. }, Pointer::Release { at, time }) => {
                self.handle(Pointer::Drag { at });
                self.finish_drag(time);
            }
            (Mode::Drawing { .. }, Pointer::Grow { tool }) => self.grow_drag(tool, origin),
            (Mode::Drawing { .. }, Pointer::Finish { time }) => self.finish_drag(time),
            (
                Mode::Drawing {
                    strokes,
                    ink_removed,
                    drag,
                    ..
                },
                Pointer::Clear,
            ) => {
                *ink_removed = true;
                for drawn in strokes.drain(..).chain(match drag.take() {
                    Some(Drag::Ink(drawn)) => Some(drawn),
                    _ => None,
                }) {
                    drawn.remove();
                }
            }
            (Mode::Selecting { from, to, .. }, Pointer::SelectFrom { at }) => {
                *from = Some(at);
                *to = at;
                self.draw_outline(origin);
            }
            (Mode::Selecting { to, .. }, Pointer::SelectTo { at }) => {
                *to = at;
                self.draw_outline(origin);
            }
            (
                Mode::Selecting {
                    from, to, reply, ..
                },
                Pointer::Select,
            ) => {
                // Only the dimmed display can be chosen, wherever the drag ended.
                let area =
                    from.and_then(|from| Rect::spanning(from, *to).intersect(&self.display.bounds));
                let meant =
                    area.filter(|area| area.width >= MIN_AREA_SIDE && area.height >= MIN_AREA_SIDE);
                if let Some(reply) = reply.take()
                    && reply.send(meant).is_err()
                {
                    tracing::debug!("nobody waited for the area");
                }
                return true;
            }
            (Mode::Selecting { reply, .. }, Pointer::CancelSelection) => {
                if let Some(reply) = reply.take()
                    && reply.send(None).is_err()
                {
                    tracing::debug!("nobody waited for the area");
                }
                return true;
            }
            _ => {}
        }
        false
    }

    /// Goes on with a stroke in progress as if it had been `tool`'s from its press; an erase ends,
    /// since what it took is gone.
    fn grow_drag(&mut self, tool: Tool, origin: Point) {
        let Mode::Drawing { drag, .. } = &mut self.mode else {
            return;
        };
        let Some(Drag::Ink(drawn)) = drag else {
            *drag = None;
            return;
        };
        match tool {
            Tool::Pen => drawn.stroke.reshape(Shape::Pen),
            Tool::Rectangle => drawn.stroke.reshape(Shape::Rectangle),
            Tool::Eraser => {
                let last = drawn.stroke.end();
                drawn.remove();
                *drag = Some(Drag::Erase { last });
                self.erase(last, last);
                return;
            }
        }
        drawn.update(origin);
    }

    /// Ends the drag in progress and sends the drawing it made, if one was meant.
    fn finish_drag(&mut self, time: MonotonicTime) {
        let Mode::Drawing {
            strokes,
            ink_removed,
            drag,
            drawings,
        } = &mut self.mode
        else {
            return;
        };
        let Some(Drag::Ink(drawn)) = drag.take() else {
            return;
        };
        if drawn.stroke.is_accidental(SCALE) {
            drawn.remove();
            return;
        }
        let after_removal = std::mem::take(ink_removed);
        let drawing = drawn.stroke.finish(time, SCALE, after_removal);
        if drawings.send(drawing).is_err() {
            tracing::debug!("a drawing finished after the daemon stopped");
        }
        strokes.push(drawn);
    }

    fn erase(&mut self, from: Point, to: Point) {
        let Mode::Drawing {
            strokes,
            ink_removed,
            ..
        } = &mut self.mode
        else {
            return;
        };
        strokes.retain(|drawn| {
            let touched = drawn.stroke.touched_by(from, to, SCALE);
            if touched {
                *ink_removed = true;
                drawn.remove();
            }
            !touched
        });
    }

    fn draw_outline(&self, origin: Point) {
        let Mode::Selecting {
            from: Some(from),
            to,
            outline,
            ..
        } = &self.mode
        else {
            return;
        };
        let area = Rect::spanning(*from, *to);
        let corners = [
            Point {
                x: area.x,
                y: area.y,
            },
            Point {
                x: area.x + area.width,
                y: area.y,
            },
            Point {
                x: area.x + area.width,
                y: area.y + area.height,
            },
            Point {
                x: area.x,
                y: area.y + area.height,
            },
            Point {
                x: area.x,
                y: area.y,
            },
        ];
        outline.setPath(Some(&path(&corners, origin)));
    }
}

impl Drawn {
    fn new(root: &CALayer, shape: Shape, at: Point, time: MonotonicTime, origin: Point) -> Self {
        let (halo, ink) = (shape_layer(), shape_layer());
        halo.setStrokeColor(Some(&CGColor::new_srgb(
            0.0,
            0.0,
            0.0,
            f64::from(HALO_ALPHA) / 255.0,
        )));
        halo.setLineWidth((INK.width + HALO) * SCALE);
        ink.setStrokeColor(Some(&ink_color()));
        ink.setLineWidth(INK.width * SCALE);
        // The halo goes under the whole stroke, so it never darkens the ink of its own joints.
        root.addSublayer(&halo);
        root.addSublayer(&ink);
        let drawn = Self {
            stroke: Stroke::new(shape, at, time),
            halo,
            ink,
        };
        drawn.update(origin);
        drawn
    }

    /// Shows the stroke's current outline.
    fn update(&self, origin: Point) {
        let outline = self.stroke.outline();
        let path = path(&outline, origin);
        self.halo.setPath(Some(&path));
        self.ink.setPath(Some(&path));
    }

    fn remove(&self) {
        self.halo.removeFromSuperlayer();
        self.ink.removeFromSuperlayer();
    }
}

/// A shape layer that strokes its path with round caps and joins and fills nothing.
fn shape_layer() -> Retained<CAShapeLayer> {
    let layer = CAShapeLayer::new();
    layer.setFillColor(None);
    layer.setLineCap(line_cap());
    layer.setLineJoin(line_join());
    layer
}

fn ink_color() -> CFRetained<CGColor> {
    CGColor::new_srgb(
        f64::from(INK.color.red) / 255.0,
        f64::from(INK.color.green) / 255.0,
        f64::from(INK.color.blue) / 255.0,
        1.0,
    )
}

/// The path through `points`, moved from global coordinates to the panel's; a single point
/// gives a zero-length segment, which round caps draw as a dot.
#[expect(
    unsafe_code,
    reason = "building a path takes an optional transform as a raw pointer"
)]
fn path(points: &[Point], origin: Point) -> CFRetained<CGMutablePath> {
    let path = CGMutablePath::new();
    let mut local = points
        .iter()
        .map(|point| (point.x - origin.x, point.y - origin.y));
    if let Some((x, y)) = local.next() {
        // SAFETY: a null transform means none, which the functions accept.
        unsafe {
            CGMutablePath::move_to_point(Some(&path), std::ptr::null(), x, y);
            CGMutablePath::add_line_to_point(Some(&path), std::ptr::null(), x, y);
        }
    }
    for (x, y) in local {
        // SAFETY: as above.
        unsafe { CGMutablePath::add_line_to_point(Some(&path), std::ptr::null(), x, y) };
    }
    path
}

#[expect(
    unsafe_code,
    reason = "Core Animation's line style names are extern statics, which Rust reads only unsafely"
)]
fn line_cap() -> &'static objc2_quartz_core::CAShapeLayerLineCap {
    // SAFETY: Core Animation sets this constant when it loads and never changes it.
    unsafe { kCALineCapRound }
}

#[expect(
    unsafe_code,
    reason = "Core Animation's line style names are extern statics, which Rust reads only unsafely"
)]
fn line_join() -> &'static objc2_quartz_core::CAShapeLayerLineJoin {
    // SAFETY: Core Animation sets this constant when it loads and never changes it.
    unsafe { kCALineJoinRound }
}
