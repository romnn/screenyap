//! The clipboard: the overlay owns the CLIPBOARD selection and answers requests for its text,
//! which XWayland passes on to Wayland apps.

use color_eyre::eyre;
use x11rb::NONE;
use x11rb::protocol::xproto::{
    self, AtomEnum, ConnectionExt as _, EventMask, PropMode, SelectionNotifyEvent,
    SelectionRequestEvent,
};
use x11rb::wrapper::ConnectionExt as _;

use super::state::State;

impl State {
    /// Answers another client asking for the clipboard's contents.
    pub(super) fn serve_selection(&self, request: &SelectionRequestEvent) -> eyre::Result<()> {
        let atoms = &self.setup.atoms;
        // Clients from before ICCCM 2 leave the property out and expect the target's name.
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let text_targets = [
            atoms.utf8_string,
            atoms.text,
            atoms.text_plain,
            atoms.text_plain_utf8,
        ];
        let served = match &self.clipboard {
            Some(_) if request.selection != atoms.clipboard => false,
            Some(_) if request.target == atoms.targets => {
                let targets = [
                    atoms.targets,
                    atoms.utf8_string,
                    atoms.text,
                    atoms.text_plain,
                    atoms.text_plain_utf8,
                    AtomEnum::STRING.into(),
                ];
                self.connection.change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &targets,
                )?;
                true
            }
            Some(text)
                if text_targets.contains(&request.target)
                    || request.target == u32::from(AtomEnum::STRING) =>
            {
                let kind = if request.target == u32::from(AtomEnum::STRING) {
                    AtomEnum::STRING.into()
                } else {
                    atoms.utf8_string
                };
                self.connection.change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    kind,
                    text,
                )?;
                true
            }
            _ => false,
        };
        let notify = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if served { property } else { NONE },
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, notify)?;
        Ok(())
    }
}
