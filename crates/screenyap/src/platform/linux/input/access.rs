//! Access to keyboards, which `/dev/input` grants only to root and the `input` group.
//!
//! `screenyap setup` grants it in one of two ways, which [`KeyboardAccess`] chooses:
//!
//! - **A udev rule**, the default, tags keyboards for `uaccess`, so logind gives the user logged
//!   in at the computer access to them, as it does for sound cards and cameras.
//!   It takes effect without logging out.
//! - **The `input` group** covers every input device and every session, SSH included, but takes
//!   effect at the next login.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use indoc::{indoc, printdoc};
use zbus::OwnedObjectPath;

use crate::platform::KeyboardAccess;

/// Where the rule goes; it must sort before `73-seat-late.rules`, which applies `uaccess`.
const RULE_PATH: &str = "/etc/udev/rules.d/70-screenyap.rules";

/// The rule; `udevadm verify` checks its syntax.
const RULE: &str = indoc! {r#"
    # Installed by `screenyap setup`.
    #
    # screenyap reads key presses and releases to start recordings and to draw while a key
    # chord is held, and when mouse buttons are pressed, to log clicks in a recording.
    # This rule lets the person logged in at this computer read and write keyboards and mice,
    # as logind lets them use sound cards and cameras.
    # To take the access back, delete this file and restart the computer.
    SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_KEYBOARD}=="1", TAG+="uaccess"
    SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_MOUSE}=="1", TAG+="uaccess"
"#};

/// The group `/dev/input` gives every input device to, which systemd creates.
const INPUT_GROUP: &str = "input";

/// Where the commands run as root are looked up, rather than on the caller's `PATH`.
const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Lets this user read keyboards the way `access` says, asking for their password through
/// `sudo`.
///
/// # Errors
///
/// Returns an error when `sudo` or a command it runs fails, or for the udev rule, when this
/// user is not the one logged in at the computer, which is all `uaccess` grants to.
pub async fn setup(access: KeyboardAccess) -> eyre::Result<()> {
    match access {
        KeyboardAccess::UdevRule => install_rule().await,
        KeyboardAccess::InputGroup => join_input_group(),
    }
}

/// Installs the udev rule and applies it to the keyboards plugged in now.
async fn install_rule() -> eyre::Result<()> {
    eyre::ensure!(
        owns_the_seat().await?,
        "logind gives keyboards only to whoever is logged in at the computer itself, and that is \
         not this user right now, as over SSH; run `screenyap setup --keyboard-access \
         input-group` instead"
    );
    printdoc! {"
        screenyap reads key presses and releases from the keyboard to start recordings and to
        draw while a key chord is held, and when mouse buttons are pressed, to log clicks.
        Linux lets only root and the input group use keyboards and mice, so this installs
        {RULE_PATH}. It lets whoever is logged in at this computer, now or later, read and write
        keyboards and mice from any program they run, also over SSH, as the input group does:
        those programs can see their key presses and clicks and type as them. To take this back,
        delete that file and restart the computer.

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
        ],
        None,
    )?;
    eyre::ensure!(
        super::keyboard_readable(),
        "the rule is installed, but no keyboard is readable yet; restarting the computer \
         applies it"
    );
    if super::pointer_readable() {
        println!("Done: screenyap can read the keyboard and the mouse now.");
    } else {
        println!(
            "Done: screenyap can read the keyboard now; no mouse is readable, so clicks are not logged."
        );
    }
    Ok(())
}

/// Adds this user to the `input` group, which applies at their next login.
fn join_input_group() -> eyre::Result<()> {
    let getent = system_tool("getent")?;
    let entry =
        output(&getent, &["group", INPUT_GROUP]).wrap_err("this system has no input group")?;
    let group = Group::parse(&entry).ok_or_eyre(format!("failed to parse `{entry}`"))?;

    // This login is in the group already.
    let groups = rustix::process::getgroups().wrap_err("failed to list this login's groups")?;
    let primary = rustix::process::getegid();
    if std::iter::once(primary)
        .chain(groups)
        .any(|gid| gid.as_raw() == group.id)
    {
        eyre::ensure!(
            super::keyboard_readable(),
            "this login is in the input group, but no keyboard is readable; this system's udev \
             rules give keyboards to another group"
        );
        println!("Done: this login is in the input group and can read the keyboard.");
        return Ok(());
    }

    // The user joined, but this login started before.
    let user = output(&system_tool("id")?, &["-un"])?;
    if group.members.iter().any(|member| *member == user) {
        println!("You are in the input group already: log out and in again to apply it.");
        return Ok(());
    }

    printdoc! {"
        screenyap reads key presses and releases from the keyboard to start recordings and to
        draw while a key chord is held. Linux lets only root and the input group use keyboards,
        so this adds {user} to the input group. It lets every program {user} runs, in every
        session, also over SSH, read and write every input device: keyboards, mice and
        touchpads. Those programs can see your key presses and type as you. To take this back,
        run `sudo gpasswd -d {user} {INPUT_GROUP}` and log in again.

        sudo asks for your password to do it.
    "};
    let sudo = system_tool("sudo")?;
    let usermod = system_tool("usermod")?;
    run_as_root(
        &sudo,
        &[
            &usermod,
            Path::new("--append"),
            Path::new("--groups"),
            Path::new(INPUT_GROUP),
            Path::new(&user),
        ],
        None,
    )?;
    println!("Done: log out and in again, then start screenyap.");
    Ok(())
}

/// A group as `getent group` prints it.
#[derive(Debug, PartialEq, Eq)]
struct Group<'a> {
    id: u32,
    /// The users the group lists, without those whose primary group it is.
    members: Vec<&'a str>,
}

impl<'a> Group<'a> {
    /// Parses one `name:password:id:member,member` line.
    fn parse(entry: &'a str) -> Option<Self> {
        let mut fields = entry.split(':');
        let (_name, _password) = (fields.next()?, fields.next()?);
        let id = fields.next()?.parse().ok()?;
        let members = fields
            .next()?
            .split(',')
            .filter(|member| !member.is_empty())
            .collect();
        Some(Self { id, members })
    }
}

/// Runs `program` as this user and returns what it prints, trimmed.
fn output(program: &Path, args: &[&str]) -> eyre::Result<String> {
    let described = format!("{} {}", program.display(), args.join(" "));
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .wrap_err_with(|| format!("failed to run `{described}`"))?;
    eyre::ensure!(
        output.status.success(),
        "`{described}` failed with {}",
        output.status
    );
    let text = String::from_utf8(output.stdout)
        .wrap_err_with(|| format!("`{described}` printed text that is not UTF-8"))?;
    Ok(text.trim().to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_entry_parses_with_and_without_members() {
        assert_eq!(
            Group::parse("input:x:104:alice,bob"),
            Some(Group {
                id: 104,
                members: vec!["alice", "bob"],
            })
        );
        // A group nobody joins lists no members, rather than one empty name.
        assert_eq!(
            Group::parse("input:x:104:"),
            Some(Group {
                id: 104,
                members: vec![],
            })
        );
        assert_eq!(Group::parse("input:x:not-a-number:"), None);
    }
}
