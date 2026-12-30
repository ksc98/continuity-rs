# continuity-rs

An experimental Linux user service for sharing the clipboard with one trusted iPhone. Copy text or an image on either device and paste on the other. Runs without Python, a Mac, a relay server or a companion iOS app.

## Setup

Use a recent stable Rust toolchain, systemd, usbmuxd, pkg-config, libheif development headers and a working Wayland data-control or X11 desktop. A StatusNotifier host shows the optional tray menu.

1. Install from this checkout with `make install` and put `~/.local/bin` on your PATH.
2. Attach one unlocked iPhone by USB and run `continuity pair`. Confirm Trust on the phone when prompted.
3. If Developer Mode is off, Continuity requests the hidden switch in Settings → Privacy & Security → Developer Mode. Turn it on, confirm the restart, unlock and confirm again. Rerun `continuity pair` and approve pairing. Use `continuity developer-mode` to check USB trust and reveal the switch separately.
4. If the developer image is missing, provide your own Xcode iOS_DDI directory under `$XDG_DATA_HOME/continuity/ddi/iOS_DDI` (default `~/.local/share/continuity/ddi/iOS_DDI`). Include Restore and its BuildManifest. Installation can require Apple personalization and network access after a reboot.
5. Run `continuity enable` and check `continuity status`. The service first tries the paired phone via LAN discovery (Ethernet or Wi-Fi) and falls back to USB. Use `continuity run --usb` in the foreground to force USB while the service is stopped.

On a compositor that starts outside systemd, import its display environment into the user manager first. Use only one sync engine at a time. Restart the service after replacing the binary. Stop it with `continuity disable`.

## Controls

`continuity status` shows the device, transport, last clipboard metadata request time and transfer counts. Milliseconds include phone processing time.

Run `continuity speed-test` to measure file transfers over the paired LAN tunnel, or add `--usb` for a cable. It uploads 4 MiB of random data, reads it back, verifies the bytes and removes the temporary file. Use `--mib 16` to change the size (1–64 MiB). This measures Apple File Conduit throughput, including protocol overhead. It leaves both clipboards alone. AirDrop uses a separate Wi-Fi link.

The tray rings turn blue when AirDrop is listening. For 3.5 seconds after a clipboard sync or when an AirDrop transfer starts, a blue ripple moves outward for sends and a green ripple moves inward for receives. Left-click the tray icon to pause or resume clipboard sync. While sync is paused, the entire icon stays orange, including during AirDrop transfers. Right-click for AirDrop controls. You can also use `continuity pause` and `continuity resume`. Restarting resets pause.

The optional proximity lock uses BlueZ connection state on hci0. Use `bluetoothctl devices Paired` to find the connected phone and run `continuity proximity ADDRESS`. After seeing it connected, the service requests a session lock through loginctl after 30 seconds of confirmed disconnection. Use `continuity proximity off` to disable. Bluetooth can drop within range or remain connected at a distance. Keep the desktop's own idle lock enabled. No automatic unlock.

## Privacy and limits

Developer pairing grants significant access to the phone. Keep pairing files private. Clipboard sharing includes unmarked secrets. The service skips recognized confidentiality hints, but apps can omit them. Continuity keeps no clipboard history. Other clipboard managers can retain their own copies.

The daemon watches iOS notifications and checks for missed changes after 15 seconds of inactivity. Reconnection establishes a baseline without replaying either clipboard. A later desktop selection cancels an incoming stale read. Truly simultaneous copies have no shared clock. Phone transfers depend on iOS exposing the data. App-private bytes may have no Linux consumer. Referenced files are not fetched. The phone can receive plain text and PNG. Desktop reads are capped at 32 MiB and incoming Linux offers at 128 MiB. Image conversion is limited to 40 megapixels.

## Development

Run `make check` for formatting, Clippy, unit tests and the X11 round trip under Xvfb. For live testing, use a dedicated paired phone, copy unique text and an image both ways, compare the destination bytes and confirm the counters stop after one transfer.

Independent software, unaffiliated with Apple. MIT licensed.

## Experimental AirDrop

The Linux app uses the [Owly Rust libraries](https://github.com/t4t5/omdrop-owl) for AWDL radio management, discovery, TLS and file transfer. The CLI and tray own the transfer lifecycle, local approval and cancellation. Clipboard sync does not use the radio helper.

Install the BlueZ and OpenSSL development files, system D-Bus development files and a C toolchain for the build. For transfers use BlueZ, a supported Wi-Fi adapter, NetworkManager, polkit and Zenity for graphical questions. Some exclusive-mode cards require hostapd. Use the following commands from this checkout.

```sh
make install
make install-radio
continuity drop doctor
continuity drop send ./example.png
continuity drop receive
```

The optional `install-radio` recipe installs a root-owned executable in `/usr/local/libexec` without setuid or background authorization. Only the radio helper needs elevation. The terminal uses sudo and tray sessions use pkexec or existing non-interactive sudo permission. One-shot sessions expire after ten minutes. Closing the control pipe or stopping the service releases the radio. Exclusive mode needs a spare disconnected adapter and temporarily takes it out of NetworkManager. The experimental MT7922 profile uses a temporary access point on channel 6 if active monitor is unavailable. No kernel patch is installed. A successful doctor report does not establish iPhone interoperability.

### Continuous receiving

Turn on Wi-Fi, then right-click the tray icon and select **Always receive AirDrop**. The service remembers the choice across restarts and retries after radio loss. Check `continuity status` for **AirDrop Listening**. Clipboard pause works independently. Uncheck the item to stop advertising. Reinstall both binaries and rerun `continuity enable` when upgrading an older service unit.

The allowlist starts empty. For a known incoming transfer, choose **Accept once**, **Decline** or **Always allow**. The last option pins the sender's TLS client certificate and automatically accepts future files and web links, including opening web pages in Chrome. Confirm the sender before enrolling. The displayed name is unverified. A new certificate needs approval again. Senders without a certificate prompt every time. Use **AirDrop allowlist → Forget** in the tray to revoke a certificate. The receiver driver is adapted from owly-airdrop 0.1.0 to associate the certificate with its request (see [license](LICENSE-owly)).

### One-shot transfers

Set the iPhone to **Everyone for 10 Minutes** to receive. Verify the nearby device before approving. Names are self-reported and do not authenticate another user. Sending supports regular files. Discovery records expire after at most 15 seconds unless refreshed. The phone may cache entries separately. Receiving reuses a random discovery ID for the current login and advertises the short Linux hostname. With continuous receiving off, `continuity drop receive` exits after one accepted transfer. Use `continuity drop receive --auto-accept` to accept the first valid offer from any nearby sender without a prompt. Use this only in a trusted setting. Files go to `~/Downloads/Continuity` or the directory selected with `--directory`. HTTP and HTTPS links open in Google Chrome. Other string items, batches of more than eight web links and links received without Chrome are saved as text. Auto-accept allows nearby senders to open web pages. File content is saved without filtering by extension. Offers are limited to 128 items and archives to 2 GiB of file data. Keep the receiving window short, particularly in public spaces.

The local TLS test covers discovery, rejection, link delivery and byte-for-byte file verification. An iPhone web link reached Chrome on Linux. File uploads from a real iPhone remain unverified. The protocol library accepts file offers and string lists separately. A single offer combining both is unsupported.

When connected, the service shares its developer tunnel with iTop over a same-user Unix socket (`$XDG_RUNTIME_DIR/continuity-itop.sock`). Each session exposes RSD and the instrument, lockdown, diagnostics, notification, trace and crash-report services. Disconnecting closes all relay streams.
