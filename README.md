# Wheelflip

**Use traditional mouse wheel scrolling and natural trackpad scrolling on the same Mac.** Wheelflip is a small background utility written in Rust. It reverses the scroll wheel and leaves smooth scrolling on trackpads and Magic Mouse unchanged.

## Install

Leave **Natural scrolling** on in System Settings. With Git and Rust 1.89 or later installed, run these commands in Terminal.

```sh
git clone https://github.com/mistfield/wheel-flip.git
cd wheel-flip
cargo build --release --locked
./target/release/wheelflip install
```

Open **System Settings → Privacy & Security → Accessibility** and enable **Wheelflip**. macOS requires this permission to change scroll events. Wheelflip starts working as soon as you grant access and starts automatically at login.

By default, Wheelflip reverses both axes of the mouse wheel. To reverse only vertical scrolling, use `./target/release/wheelflip install --no-horizontal` for the last step.

## Commands

Run these from the repository folder. Terminal messages are in Russian.

| Command | What it does |
| --- | --- |
| `./target/release/wheelflip status` | Show the running state, permission status and recent log entries. |
| `./target/release/wheelflip monitor` | Print scroll events without changing them. Press Ctrl+C to stop. |
| `./target/release/wheelflip run` | Run in the foreground. The login agent uses this command too. It accepts `--no-horizontal`. |
| `./target/release/wheelflip install` | Install or update the app and start it at login. |
| `./target/release/wheelflip uninstall` | Stop Wheelflip and remove the installed app, login agent and log. |
| `./target/release/wheelflip help` | List commands and options. |
| `./target/release/wheelflip version` | Print the version. |

## Update

From the repository folder, pull the latest changes and reinstall. Include `--no-horizontal` again if you use it.

```sh
git pull --ff-only
cargo build --release --locked
./target/release/wheelflip install
```

If the build signature changes, the installer resets the old permissions. Enable **Wheelflip** in Accessibility again when prompted.

## How it works

macOS uses one **Natural scrolling** setting for the mouse and trackpad. Wheelflip uses a Core Graphics event tap (`CGEventTap`) to reverse discrete wheel events while leaving continuous events alone.

- [Scroll direction](src/scroll.rs) depends on `kCGScrollWheelEventIsContinuous`. A value of zero identifies discrete wheel events. Wheelflip reads the whole-line, accelerated fractional-line and pixel deltas before reversing their signs. It writes whole lines first because Core Graphics recalculates the other two fields on that write. The `invert_keeps_acceleration` test checks this with a real Core Graphics event.
- [The event loop](src/tap.rs) re-enables the tap if macOS disables it under load. If you revoke access, Wheelflip waits for permission to return.
- [Permission checks](src/permissions.rs) run in a fresh child process with `--check-access` while Wheelflip waits. This avoids stale results cached by macOS. Wheelflip restarts itself once access is granted.
- [The login agent](src/agent.rs) starts Wheelflip through `launchd`. A lock prevents two instances from reversing each event twice.
- [Native bindings](src/ffi.rs) connect the Rust code to macOS frameworks.

Run `cargo test --locked` to test the event handling, command-line options and login agent configuration.

## Installed files

| File | Purpose |
| --- | --- |
| `~/Library/Application Support/Wheelflip/Wheelflip.app` | Background app listed in Accessibility |
| `~/Library/LaunchAgents/local.wheelflip.plist` | Login agent configuration |
| `~/Library/Logs/wheelflip.log` | Activity log |
