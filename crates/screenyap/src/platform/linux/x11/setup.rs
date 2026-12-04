//! The X resources the overlay draws with: its windows, cursor, graphics context and atoms.

use color_eyre::eyre::{self, OptionExt as _};
use x11rb::connection::Connection as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, Atom, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConnectionExt as _,
    CreateGCAux, CreateWindowAux, EventMask, Gcontext, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, NONE};

/// The X cursor font's crosshair glyph.
const CROSSHAIR_GLYPH: u16 = 34;

/// How far the overlay windows reach past every edge of the screen, in pixels.
///
/// Mutter treats an override-redirect window exactly the size of a monitor or of the screen as
/// fullscreen, and GNOME Shell hides its top bar for as long as such a window is mapped.
/// Window coordinates are therefore screen coordinates plus this.
pub(super) const OVERHANG: i16 = 1;

/// The X resources the overlay created.
pub(super) struct Setup {
    pub(super) root: Window,
    pub(super) windows: Windows,
    /// For drawing on the 32-bit windows.
    pub(super) gc: Gcontext,
    pub(super) atoms: Atoms,
    pub(super) size: (u16, u16),
}

#[derive(Clone, Copy)]
pub(super) struct Windows {
    pub(super) ink: Window,
    pub(super) catch: Window,
    /// Never mapped; receives wake-ups and owns the clipboard.
    pub(super) control: Window,
}

pub(super) struct Atoms {
    pub(super) wake: Atom,
    pub(super) clipboard: Atom,
    pub(super) targets: Atom,
    pub(super) utf8_string: Atom,
    pub(super) text: Atom,
    pub(super) text_plain: Atom,
    pub(super) text_plain_utf8: Atom,
}

impl Setup {
    pub(super) fn create(connection: &RustConnection, screen: usize) -> eyre::Result<Self> {
        let screen = connection
            .setup()
            .roots
            .get(screen)
            .ok_or_eyre("the X server has no such screen")?;
        let root = screen.root;
        let size = (screen.width_in_pixels, screen.height_in_pixels);
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == 32)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.class == xproto::VisualClass::TRUE_COLOR)
            .ok_or_eyre("the X server has no 32-bit visual for a transparent overlay")?
            .visual_id;

        let colormap = connection.generate_id()?;
        connection.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
        let crosshair = crosshair_cursor(connection)?;

        let overlay_window = |event_mask: EventMask, cursor: u32| -> eyre::Result<Window> {
            let window = connection.generate_id()?;
            connection.create_window(
                32,
                window,
                root,
                -OVERHANG,
                -OVERHANG,
                overhung(size.0),
                overhung(size.1),
                0,
                WindowClass::INPUT_OUTPUT,
                visual,
                &CreateWindowAux::new()
                    .background_pixel(0)
                    .border_pixel(0)
                    .colormap(colormap)
                    .override_redirect(1)
                    .event_mask(event_mask)
                    .cursor(cursor),
            )?;
            Ok(window)
        };
        let ink = overlay_window(EventMask::EXPOSURE, NONE)?;
        connection.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            ink,
            0,
            0,
            &[],
        )?;
        let catch = overlay_window(
            EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::ENTER_WINDOW
                | EventMask::EXPOSURE,
            crosshair,
        )?;
        let control = connection.generate_id()?;
        connection.create_window(
            COPY_DEPTH_FROM_PARENT,
            control,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        // Screen size changes, such as a monitor plugged in, arrive on the root window.
        connection.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?;
        let gc = connection.generate_id()?;
        connection.create_gc(gc, catch, &CreateGCAux::new().graphics_exposures(0))?;

        let atoms = Atoms::intern(connection)?;
        connection.flush()?;
        Ok(Self {
            root,
            windows: Windows {
                ink,
                catch,
                control,
            },
            gc,
            atoms,
            size,
        })
    }
}

impl Atoms {
    fn intern(connection: &RustConnection) -> eyre::Result<Self> {
        let intern = |name: &[u8]| -> eyre::Result<Atom> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        Ok(Self {
            wake: intern(b"_SCREENYAP_WAKE")?,
            clipboard: intern(b"CLIPBOARD")?,
            targets: intern(b"TARGETS")?,
            utf8_string: intern(b"UTF8_STRING")?,
            text: intern(b"TEXT")?,
            text_plain: intern(b"text/plain")?,
            text_plain_utf8: intern(b"text/plain;charset=utf-8")?,
        })
    }
}

/// A crosshair from the X cursor font, black on white.
fn crosshair_cursor(connection: &RustConnection) -> eyre::Result<xproto::Cursor> {
    let font = connection.generate_id()?;
    connection.open_font(font, b"cursor")?;
    let cursor = connection.generate_id()?;
    connection.create_glyph_cursor(
        cursor,
        font,
        font,
        CROSSHAIR_GLYPH,
        CROSSHAIR_GLYPH + 1,
        0,
        0,
        0,
        0xFFFF,
        0xFFFF,
        0xFFFF,
    )?;
    connection.close_font(font)?;
    Ok(cursor)
}

/// A screen side's length with the overhang on both ends.
pub(super) fn overhung(side: u16) -> u16 {
    side.saturating_add(OVERHANG.unsigned_abs() * 2)
}
