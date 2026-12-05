//! Desktop notifications through the freedesktop notification service, and opening a
//! recording's folder when its notification is clicked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use futures_util::StreamExt as _;
use parking_lot::Mutex;

/// The action a notification service invokes when the notification itself is clicked.
const CLICKED: &str = "default";

/// How long the file manager may take to show a folder before the desktop's opener is tried.
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

#[zbus::proxy(
    interface = "org.freedesktop.FileManager1",
    default_service = "org.freedesktop.FileManager1",
    default_path = "/org/freedesktop/FileManager1"
)]
trait FileManager {
    fn show_folders(&self, uris: &[&str], startup_id: &str) -> zbus::Result<()>;
}

/// A notification, as the server that showed it numbers it: a restarted server reuses numbers.
type NotificationId = (String, u32);

/// A clickable notification: the folder it opens, and the activation token its click brought.
#[derive(Debug)]
struct Clickable {
    folder: PathBuf,
    token: String,
}

/// Shows notifications, and opens the folder of one that names a folder when it is clicked.
#[derive(Debug)]
pub struct Notifier {
    notifications: zbus::Proxy<'static>,
    /// The notifications that open a folder, registered as soon as the service answers.
    ///
    /// A click handled before its notification is registered, in the moment after the service
    /// answers, opens nothing.
    clickable: Arc<Mutex<HashMap<NotificationId, Clickable>>>,
}

impl Notifier {
    /// Starts listening for clicks on screenyap's notifications.
    ///
    /// # Errors
    ///
    /// Returns an error when the notification service's signals cannot be subscribed to.
    pub async fn start(connection: &zbus::Connection) -> eyre::Result<Self> {
        let clickable = Arc::new(Mutex::new(HashMap::new()));
        // One stream keeps the service's signals in order: GNOME sends the activation token,
        // then the click, then closes the notification.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(SERVICE)
            .path(PATH)
            .build()?;
        let mut signals = zbus::MessageStream::for_match_rule(rule, connection, None).await?;
        let file_manager = FileManagerProxy::new(connection).await?;
        tokio::spawn({
            let clickable = Arc::clone(&clickable);
            async move {
                while let Some(Ok(signal)) = signals.next().await {
                    let opens = handle(&signal, &mut clickable.lock());
                    if let Some((folder, token)) = opens {
                        // Opening runs apart, so a slow file manager holds up no later click.
                        tokio::spawn(open(file_manager.clone(), folder, token));
                    }
                }
            }
        });
        let notifications = zbus::Proxy::new(connection, SERVICE, PATH, SERVICE).await?;
        Ok(Self {
            notifications,
            clickable,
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
            .notifications
            .call_method(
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
            let number: u32 = reply.body().deserialize()?;
            let server = reply
                .header()
                .sender()
                .ok_or_eyre("the notification service's reply has no sender")?
                .to_string();
            // A relative folder would not survive the trip through a file URI.
            let folder = std::path::absolute(folder)?;
            self.clickable.lock().insert(
                (server, number),
                Clickable {
                    folder,
                    token: String::new(),
                },
            );
        }
        Ok(())
    }
}

/// Applies one of the notification service's signals, and returns the folder to open and the
/// click's activation token when it is a click on a clickable notification.
fn handle(
    signal: &zbus::Message,
    clickable: &mut HashMap<NotificationId, Clickable>,
) -> Option<(PathBuf, String)> {
    let header = signal.header();
    let server = header.sender()?.to_string();
    let body = signal.body();
    match header.member()?.as_str() {
        "ActivationToken" => {
            let (number, token): (u32, String) = body.deserialize().ok()?;
            // Only screenyap's own notifications keep a token.
            if let Some(entry) = clickable.get_mut(&(server, number)) {
                entry.token = token;
            }
            None
        }
        "ActionInvoked" => {
            let (number, action): (u32, String) = body.deserialize().ok()?;
            let entry = clickable.get(&(server, number))?;
            (action == CLICKED).then(|| (entry.folder.clone(), entry.token.clone()))
        }
        "NotificationClosed" => {
            let (number, _reason): (u32, u32) = body.deserialize().ok()?;
            clickable.remove(&(server, number));
            None
        }
        _ => None,
    }
}

/// Opens `folder` in the file manager, handing it the click's activation `token` so it comes
/// to the front, or with the desktop's opener when the file manager service fails.
///
/// A file manager that takes too long gets no fallback, since it may still show the folder.
async fn open(file_manager: FileManagerProxy<'static>, folder: PathBuf, token: String) {
    let Ok(uri) = url::Url::from_directory_path(&folder) else {
        tracing::warn!(folder = %folder.display(), "the recording's folder has no file URI");
        return;
    };
    let shown = tokio::time::timeout(
        OPEN_TIMEOUT,
        file_manager.show_folders(&[uri.as_str()], &token),
    )
    .await;
    match shown {
        Ok(Ok(())) => return,
        Ok(Err(err)) => tracing::debug!(?err, "the file manager did not show the folder"),
        Err(_) => {
            tracing::warn!("the file manager took too long to show the recording's folder");
            return;
        }
    }
    let opened = tokio::process::Command::new("xdg-open")
        .arg(&folder)
        .env("XDG_ACTIVATION_TOKEN", &token)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(OPEN_TIMEOUT, opened).await {
        Ok(Ok(status)) if status.success() => {}
        outcome => tracing::warn!(
            ?outcome,
            folder = %folder.display(),
            "failed to open the recording's folder"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal<B>(server: &str, member: &str, body: &B) -> zbus::Message
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        zbus::Message::signal(PATH, SERVICE, member)
            .sender(server)
            .build(body)
            .unwrap()
    }

    fn registered(server: &str, number: u32, folder: &str) -> HashMap<NotificationId, Clickable> {
        HashMap::from([(
            (server.to_owned(), number),
            Clickable {
                folder: PathBuf::from(folder),
                token: String::new(),
            },
        )])
    }

    /// GNOME sends the activation token, the click and the close in that order, and the click
    /// still opens the folder.
    #[test]
    fn a_click_opens_its_notifications_folder_with_its_token() {
        let mut clickable = registered(":1.7", 3, "/home/me/Videos/screenyap/take");
        let token = signal(":1.7", "ActivationToken", &(3_u32, "token"));
        assert_eq!(handle(&token, &mut clickable), None);
        let click = signal(":1.7", "ActionInvoked", &(3_u32, CLICKED));
        assert_eq!(
            handle(&click, &mut clickable),
            Some((
                PathBuf::from("/home/me/Videos/screenyap/take"),
                "token".to_owned()
            ))
        );
        let close = signal(":1.7", "NotificationClosed", &(3_u32, 2_u32));
        assert_eq!(handle(&close, &mut clickable), None);
        assert!(clickable.is_empty());
    }

    /// Signals about notifications screenyap did not show leave nothing behind and open
    /// nothing, even from a server that reuses a number.
    #[test]
    fn signals_for_other_notifications_are_ignored() {
        let mut clickable = registered(":1.7", 4, "/elsewhere");
        let token = signal(":1.7", "ActivationToken", &(9_u32, "token"));
        assert_eq!(handle(&token, &mut clickable), None);
        let click = signal(":1.9", "ActionInvoked", &(4_u32, CLICKED));
        assert_eq!(handle(&click, &mut clickable), None);
        assert_eq!(clickable.len(), 1);
        assert!(clickable.values().all(|entry| entry.token.is_empty()));
    }
}
