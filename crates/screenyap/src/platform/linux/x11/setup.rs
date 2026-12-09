//! The X resources the overlay draws with: its windows, cursor, graphics context and atoms.

use color_eyre::eyre::{self, OptionExt as _};
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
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
    /// Whether only a compositing manager makes the overlay's windows transparent, as in an X11
    /// session, rather than the Wayland compositor.
    pub(super) needs_compositing_manager: bool,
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
    /// `_NET_WM_CM_Sn` for this screen, which a compositing manager owns.
    pub(super) compositing_manager: Atom,
    pub(super) net_active_window: Atom,
    pub(super) net_frame_extents: Atom,
    pub(super) net_wm_name: Atom,
    pub(super) clipboard: Atom,
    pub(super) targets: Atom,
    pub(super) utf8_string: Atom,
    pub(super) text: Atom,
    pub(super) text_plain: Atom,
    pub(super) text_plain_utf8: Atom,
}

impl Setup {
    pub(super) fn create(
        connection: &RustConnection,
        screen: usize,
        needs_compositing_manager: bool,
    ) -> eyre::Result<Self> {
        let screen_number = screen;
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
        let gc = connection.generate_id()?;
        connection.create_gc(gc, catch, &CreateGCAux::new().graphics_exposures(0))?;

        let atoms = Atoms::intern(connection, screen_number)?;
        watch_screen(connection, root, control, &atoms, needs_compositing_manager)?;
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
            needs_compositing_manager,
        })
    }
}

impl Atoms {
    fn intern(connection: &RustConnection, screen: usize) -> eyre::Result<Self> {
        let intern = |name: &[u8]| -> eyre::Result<Atom> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        Ok(Self {
            wake: intern(b"_SCREENYAP_WAKE")?,
            compositing_manager: intern(format!("_NET_WM_CM_S{screen}").as_bytes())?,
            net_active_window: intern(b"_NET_ACTIVE_WINDOW")?,
            net_frame_extents: intern(b"_NET_FRAME_EXTENTS")?,
            net_wm_name: intern(b"_NET_WM_NAME")?,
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

/// Subscribes to what can make the screen unrecordable as it was: a resize of the root window,
/// a change of the monitor layout, and, where the overlay needs one, the compositing manager
/// starting or stopping; and in an X11 session to every press of a pointer button, which the
/// X server reports to the root window whoever it goes to, for clicks.
fn watch_screen(
    connection: &RustConnection,
    root: Window,
    control: Window,
    atoms: &Atoms,
    needs_compositing_manager: bool,
) -> eyre::Result<()> {
    connection.change_window_attributes(
        root,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )?;
    connection.randr_select_input(root, NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE)?;
    if !needs_compositing_manager {
        return Ok(());
    }
    // Raw events reach the root window whatever holds the pointer from XInput 2.1 on.
    connection.xinput_xi_query_version(2, 1)?.reply()?;
    connection.xinput_xi_select_events(
        root,
        &[xinput::EventMask {
            deviceid: u16::from(bool::from(xinput::Device::ALL_MASTER)),
            mask: vec![xinput::XIEventMask::RAW_BUTTON_PRESS],
        }],
    )?;
    connection.xfixes_query_version(5, 0)?.reply()?;
    connection.xfixes_select_selection_input(
        control,
        atoms.compositing_manager,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE,
    )?;
    Ok(())
}

/// A screen side's length with the overhang on both ends.
pub(super) fn overhung(side: u16) -> u16 {
    side.saturating_add(OVERHANG.unsigned_abs() * 2)
}
