//! Desktop notifications through the freedesktop notification service, and opening a
//! recording's folder when its notification is clicked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre;
use futures_util::StreamExt as _;
use parking_lot::Mutex;

/// The action a notification service invokes when the notification itself is clicked.
const CLICKED: &str = "default";

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.FileManager1",
    default_service = "org.freedesktop.FileManager1",
    default_path = "/org/freedesktop/FileManager1"
)]
trait FileManager {
    fn show_folders(&self, uris: &[&str], startup_id: &str) -> zbus::Result<()>;
}

/// Shows notifications, and opens the folder of one that names a folder when it is clicked.
#[derive(Debug)]
pub struct Notifier {
    connection: zbus::Connection,
    /// The folder each clickable notification opens, until it closes.
    folders: Arc<Mutex<HashMap<u32, PathBuf>>>,
}

impl Notifier {
    /// Starts listening for clicks on screenyap's notifications.
    ///
    /// # Errors
    ///
    /// Returns an error when the notification service's signals cannot be subscribed to.
    pub async fn start(connection: &zbus::Connection) -> eyre::Result<Self> {
        let folders = Arc::new(Mutex::new(HashMap::<u32, PathBuf>::new()));
        let notifications = NotificationsProxy::new(connection).await?;
        let mut clicks = notifications.receive_action_invoked().await?;
        let mut closes = notifications.receive_notification_closed().await?;
        let file_manager = FileManagerProxy::new(connection).await?;
        tokio::spawn({
            let folders = Arc::clone(&folders);
            async move {
                loop {
                    tokio::select! {
                        Some(click) = clicks.next() => {
                            let Ok(args) = click.args() else { continue };
                            let folder = folders.lock().get(&args.id).cloned();
                            if let (Some(folder), CLICKED) = (folder, args.action_key.as_str()) {
                                open(&file_manager, &folder).await;
                            }
                        }
                        Some(close) = closes.next() => {
                            if let Ok(args) = close.args() {
                                folders.lock().remove(&args.id);
                            }
                        }
                        else => break,
                    }
                }
            }
        });
        Ok(Self {
            connection: connection.clone(),
            folders,
        })
    }

    /// Shows a notification that expires as the desktop decides, and opens `folder` when it is
    /// clicked.
    ///
    /// # Errors
    ///
    /// Returns an error when the notification service cannot be reached.
    pub async fn send(&self, summary: &str, body: &str, folder: Option<&Path>) -> eyre::Result<()> {
        let actions: Vec<&str> = match folder {
            Some(_) => vec![CLICKED, "Open the folder"],
            None => Vec::new(),
        };
        let hints: HashMap<&str, zbus::Variant<'_>> = HashMap::new();
        let reply = self
            .connection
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
        if let Some(folder) = folder {
            let id: u32 = reply.body().deserialize()?;
            self.folders.lock().insert(id, folder.to_owned());
        }
        Ok(())
    }
}

/// Opens `folder` in the file manager.
async fn open(file_manager: &FileManagerProxy<'_>, folder: &Path) {
    let uri = file_uri(folder);
    if let Err(err) = file_manager.show_folders(&[&uri], "").await {
        tracing::warn!(?err, folder = %folder.display(), "failed to open the recording's folder");
    }
}

/// `path` as a `file://` URI, with every byte outside the unreserved set and `/` escaped.
fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            // Writing to a string cannot fail.
            write!(uri, "%{byte:02X}").unwrap_or_default();
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_becomes_an_escaped_file_uri() {
        assert_eq!(
            file_uri(Path::new("/home/me/Videos/screenyap/2026-12-05_16-28-27")),
            "file:///home/me/Videos/screenyap/2026-12-05_16-28-27"
        );
        assert_eq!(
            file_uri(Path::new("/home/me/My Videos/ä")),
            "file:///home/me/My%20Videos/%C3%A4"
        );
    }
}
