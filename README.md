# lights-out

A small daemon that turns off RGB lighting when `mpv` enters full-screen and restores it when `mpv` exits or closes.


## How it works

The daemon listens on the D-Bus session bus for MPRIS `PropertiesChanged` signals from `mpv`.
When any `mpv` instance sets `Fullscreen = true`, it applies the dark OpenRGB profile.
When the last full-screen `mpv` window exits or leaves full-screen, it restores the default profile.

Multiple concurrent `mpv` instances are supported: lights stay off until all of them have left full-screen.

If the D-Bus connection drops, the daemon reconnects automatically with back-off.


## Requirements

- [mpv](https://mpv.io/) built with MPRIS support.
- [OpenRGB](https://openrgb.org/) with the `openrgb` binary in `$PATH` and at least two saved profiles.
- A D-Bus session bus.


## Building

```sh
cargo build --release
```

The binary will be at `target/release/lights-out`.


## Configuration

Create `~/.config/lights-out.conf`:

```yaml
dark_profile: dark
default_profile: default
```

Both keys are optional.
If the file is absent, or a key is missing, the defaults shown above are used.

The file is looked up in XDG order: `$XDG_CONFIG_HOME/lights-out.conf` first, then each directory listed in `$XDG_CONFIG_DIRS` (default `/etc/xdg`), stopping at the first file found.


## Running automatically

A systemd user service file is included in the repository.
Install the binary and the service file, then enable the service:

```sh
install -Dm755 target/release/lights-out ~/.local/bin/lights-out
install -Dm644 lights-out.service ~/.config/systemd/user/lights-out.service
systemctl --user daemon-reload
systemctl --user enable --now lights-out
```

The service starts when the graphical session starts and stops with it.
