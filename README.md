# asteroid-assist

Talk to [Home Assistant](https://www.home-assistant.io)'s Assist from an [AsteroidOS](https://asteroidos.org)
watch.

- starts with a double press of the power key, or as an app
- speaks the answer, or only shows it when the sound is muted
- asks back when Home Assistant wants to know more
- works wherever the watch has internet, also [through the phone](https://github.com/NoszonyLab/asteroid-phone-link)
- sign-in with a QR code, no token to type
- English and Polish

Which assistant answers, in which language and with which voice is up to Home Assistant: it is its preferred
pipeline.

## Requirements

- AsteroidOS with Qt 6, on a watch with a microphone.
- Home Assistant with an Assist pipeline that has speech-to-text, at an `https://` address with a valid
  certificate.
- For the double press, the mce of [meta-fresh](https://github.com/NoszonyLab/meta-fresh), or a palm on the
  screen counts as a press of the power key: two would start Assist.
- For typing the address, when it is not found in the network,
  [asteroid-glide](https://github.com/NoszonyLab/asteroid-glide).

## Install

Build the packages as described below and install them on the watch:

```sh
opkg install assistd_*.ipk asteroid-assist_*.ipk
systemctl restart mce
```

## Sign in

1. Connect the watch and the phone to the same Wi-Fi.
2. Open **Assist** on the watch and choose the address of Home Assistant.
3. Tap for the code, scan it with the phone, check the address there and sign in.

The phone's browser has to reach the watch to bring the sign-in back. Afterwards the watch needs no Wi-Fi.

To sign out, use the settings of the app, or end the session in your profile in Home Assistant.

## Use

Press the power key twice, wait for the vibration and speak. It records until you are silent, 15 seconds at most,
and shows a red microphone meanwhile. It stops when the app is closed or the display goes off, and nothing is sent
before the app is there. Tap to end the recording or the spoken answer; press twice again, or close the app, to
cancel.

Assist closes the app that is open, as any app does. On the watchface, the display goes off and on again with the
double press: the first press blanks it at once, as ever. From the always-on display it just wakes.

To get the double press of AsteroidOS back, remove the configuration; the app keeps working:

```sh
rm /etc/mce/70-assist.conf && systemctl restart mce
```

## How it works

`assistd` waits for the double press that mce tells of on D-Bus, records, and talks to Home Assistant's websocket
API. It stops recording when the app is not there. What is said goes to Home Assistant, and from there to the
services of its pipeline.

The sign-in is OAuth with PKCE. While the code is on the screen, the watch listens on its Wi-Fi address for the
browser's redirect. The refresh token is kept in `~/.local/share/assist`, readable by the user of the watch only
and not encrypted. It has the rights of the user who signed in.

## Build

Add `layer/` to `bblayers.conf` of an AsteroidOS build and run:

```sh
bitbake asteroid-assist
```

The recipes build the last commit on `main`. The packages are in `tmp/deploy/ipk/`. After a change of
`daemon/Cargo.lock`, run `layer/update-crates.py`.

To run the tests of the daemon, which need `libpulse`, `pulseaudio`, `pactl` and `dbus-daemon`:

```sh
cargo test --manifest-path daemon/Cargo.toml
```

## License

GPL-3.0-or-later, see [`LICENSE.md`](LICENSE.md). Not affiliated with Home Assistant.
