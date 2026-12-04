//! Desktop notifications through the freedesktop notification service.

use std::collections::HashMap;

use color_eyre::eyre;

/// Shows a notification that expires as the desktop decides.
///
/// # Errors
///
/// Returns an error when the notification service cannot be reached.
pub async fn send(connection: &zbus::Connection, summary: &str, body: &str) -> eyre::Result<()> {
    let actions: Vec<&str> = Vec::new();
    let hints: HashMap<&str, zbus::Variant<'_>> = HashMap::new();
    connection
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "screenyap",
                0_u32,
                "",
                summary,
                body,
                actions,
                hints,
                -1_i32,
            ),
        )
        .await?;
    Ok(())
}
