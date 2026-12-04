//! Access to keyboards, which `/dev/input` grants only to root and the `input` group.
//!
//! `screenyap setup` installs a udev rule that tags keyboards for `uaccess`, so logind gives the
//! user logged in at the computer access to them, as it does for sound cards and cameras.
//! Unlike joining the `input` group, this takes effect without logging out.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use indoc::{indoc, printdoc};
use zbus::OwnedObjectPath;

/// Where the rule goes; it must sort before `73-seat-late.rules`, which applies `uaccess`.
const RULE_PATH: &str = "/etc/udev/rules.d/70-screenyap.rules";

/// The rule; `udevadm verify` checks its syntax.
const RULE: &str = indoc! {r#"
    # Installed by `screenyap setup`.
    #
    # screenyap reads key presses and releases to start recordings and to draw while a key
    # chord is held.
    # This rule lets the person logged in at this computer read and write keyboards, as logind
    # lets them use sound cards and cameras.
    # To take the access back, delete this file and restart the computer.
    SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_KEYBOARD}=="1", TAG+="uaccess"
"#};

/// Where the commands run as root are looked up, rather than on the caller's `PATH`.
const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Lets the user at this computer use keyboards, asking for their password through `sudo`.
///
/// # Errors
///
/// Returns an error when this user is not the one logged in at the computer, which is all
/// `uaccess` grants to, or when `sudo` or `udevadm` fails.
pub async fn setup() -> eyre::Result<()> {
    eyre::ensure!(
        owns_the_seat().await?,
        "logind gives keyboards only to whoever is logged in at the computer itself, and that is \
         not this user right now, as over SSH; join the input group instead and log in again"
    );
    printdoc! {"
        screenyap reads key presses and releases from the keyboard to start recordings and to
        draw while a key chord is held. Linux lets only root and the input group use keyboards,
        so this installs {RULE_PATH}. It lets whoever is logged in at this computer, now or
        later, read and write keyboards from any program they run, also over SSH, as the input
        group does: those programs can see their key presses and type as them. To take this
        back, delete that file and restart the computer.

        sudo asks for your password to install it.
    "};
    let sudo = system_tool("sudo")?;
    let udevadm = system_tool("udevadm")?;
    let tee = system_tool("tee")?;
    run_as_root(&sudo, &[&tee, Path::new(RULE_PATH)], Some(RULE))?;
    run_as_root(
        &sudo,
        &[&udevadm, Path::new("control"), Path::new("--reload")],
        None,
    )?;
    run_as_root(
        &sudo,
        &[
            &udevadm,
            Path::new("trigger"),
            Path::new("--settle"),
            Path::new("--action=change"),
            Path::new("--subsystem-match=input"),
            Path::new("--property-match=ID_INPUT_KEYBOARD=1"),
        ],
        None,
    )?;
    eyre::ensure!(
        super::keyboard_readable(),
        "the rule is installed, but no keyboard is readable yet; restarting the computer \
         applies it"
    );
    println!("Done: screenyap can read the keyboard now.");
    Ok(())
}

/// Whether this user is the one logged in at the computer, whom `uaccess` grants access to.
async fn owns_the_seat() -> eyre::Result<bool> {
    let system = zbus::Connection::system()
        .await
        .wrap_err("failed to connect to the system bus")?;
    let seat = zbus::Proxy::new(
        &system,
        "org.freedesktop.login1",
        "/org/freedesktop/login1/seat/seat0",
        "org.freedesktop.login1.Seat",
    )
    .await?;
    let (_, session): (String, OwnedObjectPath) = seat
        .get_property("ActiveSession")
        .await
        .wrap_err("failed to ask logind who is logged in at the computer")?;
    // The root path means nobody is.
    if session.as_str() == "/" {
        return Ok(false);
    }
    let session = zbus::Proxy::new(
        &system,
        "org.freedesktop.login1",
        session,
        "org.freedesktop.login1.Session",
    )
    .await?;
    let (user, _): (u32, OwnedObjectPath) = session
        .get_property("User")
        .await
        .wrap_err("failed to ask logind whose session is active")?;
    Ok(user == rustix::process::getuid().as_raw())
}

/// The path of a system command, found in the system's own directories.
fn system_tool(name: &str) -> eyre::Result<PathBuf> {
    SYSTEM_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .ok_or_eyre(format!(
            "{name} is not installed in {}",
            SYSTEM_DIRS.join(", ")
        ))
}

/// Runs `command` as root through `sudo`, with `input` on its standard input.
fn run_as_root(sudo: &Path, command: &[&Path], input: Option<&str>) -> eyre::Result<()> {
    let described = command
        .iter()
        .map(|part| part.display().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut child = Command::new(sudo)
        .args(command)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::inherit()
        })
        // `tee` echoes what it writes.
        .stdout(Stdio::null())
        .spawn()
        .wrap_err("failed to run sudo")?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(input.as_bytes())
            .wrap_err_with(|| format!("failed to pass the input of `sudo {described}`"))?;
    }
    let status = child
        .wait()
        .wrap_err_with(|| format!("failed to wait for `sudo {described}`"))?;
    eyre::ensure!(status.success(), "`sudo {described}` failed with {status}");
    Ok(())
}
