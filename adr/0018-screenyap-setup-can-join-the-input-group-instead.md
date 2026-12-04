# 18. `screenyap setup` can join the `input` group instead of installing the udev rule

**Status:** accepted · **Date:** 2026-12-04 · **Amends:** [ADR 13](0013-screenyap-setup-grants-keyboard-access-through-a-udev-rule.md)

## Context

[ADR 13](0013-screenyap-setup-grants-keyboard-access-through-a-udev-rule.md) grants keyboard access through a udev rule, so a new user needs no logout, and leaves the `input` group for the user to join by hand.
The rule reaches only the user logged in at the computer, so a session over SSH, or a user who wants no file of screenyap's under `/etc`, still has to know the group and the `usermod` invocation.
The daemon reads `/dev/input` the same way under either grant.

## Decision

- `keyboard_access` under `[linux]` in `config.toml` chooses how `screenyap setup` grants access: `udev-rule`, the default, or `input-group`.
  `screenyap setup --keyboard-access` overrides it for one run.
- With `input-group`, setup adds the user to the group through `sudo usermod --append --groups input`, after saying what the group grants and how to leave it.
  It changes nothing when this login is in the group already, and only says to log in again when the user joined but this login started before.
- macOS has one way, the Accessibility permission, and ignores the choice.

## Consequences

The choice is one value in two places with one precedence: the flag, then the file, then the udev rule.
The group grants more than the rule: every input device rather than keyboards, in every session of the user rather than at the computer only, and it lasts until the user leaves the group.
It takes effect at the next login, which setup says, since it cannot check a keyboard opens before then.
