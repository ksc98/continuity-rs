# continuity-rs

An experimental Linux user service for sharing the clipboard with one trusted iPhone. Copy text or an image on either device and paste on the other. Runs without Python, a Mac, a relay server or a companion iOS app.

## Setup

Use a recent stable Rust toolchain, systemd, usbmuxd, libimobiledevice, pkg-config, libheif development headers and a working Wayland data-control or X11 desktop. A StatusNotifier host shows the optional tray menu.

1. Enable Developer Mode on the iPhone. Attach it with a cable, unlock and trust this computer. Run `idevicepair pair` if USB trust is missing.
2. Install from this checkout with `cargo install --locked --path .`.
3. Run `continuity pair` with one phone attached. Confirm pairing on the phone.
4. If the developer image is missing, provide your own Xcode iOS_DDI directory under `$XDG_DATA_HOME/continuity/ddi/iOS_DDI` (default `~/.local/share/continuity/ddi/iOS_DDI`). Include Restore and its BuildManifest. Installation can require Apple personalization and network access after a reboot.
5. Run `continuity enable` and check `continuity status`. The service first tries the paired phone via local Wi-Fi discovery and falls back to USB. Use `continuity run --usb` in the foreground to force USB while the service is stopped.

On a compositor that starts outside systemd, import its display environment into the user manager first. Use only one sync engine at a time. Restart the service after replacing the binary. Stop it with `continuity disable`.

## Controls

The clipboard icon flashes blue up for a send and green down for a receive. Open its menu to pause or restore history. CLI equivalents include `continuity pause`, `resume`, `history [query]`, `restore ID`, `pin ID` (toggle), `delete ID` and `clear`. History holds up to 50 copies and 64 MiB in memory, including pins. Clearing removes pins too. Restarting loses history and resets pause.

The optional proximity lock uses BlueZ connection state on hci0. Use `bluetoothctl devices Paired` to find the connected phone and run `continuity proximity ADDRESS`. After seeing it connected, the service requests a session lock through loginctl after 30 seconds of confirmed disconnection. Use `continuity proximity off` to disable. Bluetooth can drop within range or remain connected at a distance. Keep the desktop's own idle lock enabled. No automatic unlock.

## Privacy and limits

Developer pairing grants significant access to the phone. Keep pairing files private. Clipboard sharing includes unmarked secrets. The service skips recognized confidentiality hints, but apps can omit them. History previews are visible on the session bus through the tray. Other clipboard managers can retain their own copies.

The daemon watches iOS notifications and checks for missed changes after 15 seconds of inactivity. Reconnection establishes a baseline without replaying either clipboard. A later desktop selection cancels an incoming stale read. Truly simultaneous copies have no shared clock. Phone transfers depend on iOS exposing the data. App-private bytes may have no Linux consumer. Referenced files are not fetched. The phone can receive plain text and PNG. Desktop reads are capped at 32 MiB and incoming Linux offers at 128 MiB. Image conversion is limited to 40 megapixels.

## Development

Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` and `env -u WAYLAND_DISPLAY xvfb-run -a cargo test x11_roundtrip -- --ignored`. For live testing, use a dedicated paired phone, copy unique text and an image both ways, compare the destination bytes and confirm the counters stop after one transfer.

Independent software, unaffiliated with Apple. MIT licensed.
