# Razer Auto Polling Rate

A tiny (~150–300 KB) Windows tray app that runs your Razer mouse at a low polling rate to save battery, and switches it to a high rate the moment a game from your list starts.

Rust rewrite of [nchaudhury/RazerAutoPollingRate](https://github.com/nchaudhury/RazerAutoPollingRate): a single exe with no installer, no runtime and no Razer Synapse needed.

## Install

1. Download `RazerAutoPollingRate.exe` from the [latest release](../../releases/latest).
2. Put it somewhere permanent (for example `%LOCALAPPDATA%\Programs`) and run it.

On first run it turns on **Start with Windows**. You can turn this off from the tray menu.

## Tray icon

The icon shows the mouse's **battery %**, with a charge bar underneath:

- **Blue**: idle (low) polling rate
- **Green**: a listed game is running and the high rate is active
- **Grey dash**: no mouse found (it's off, asleep or unplugged)

For a mouse without a battery, the icon shows the rate instead (`8K`, `1K`, `500`…). Hover over the icon to see the rate, battery level, charging state and the game it detected.

## Use

Click the tray icon:

- **Idle polling rate**: 125 / 250 / 500 / 1000 Hz, used when no listed game is running.
- **Edit game list…**: opens `processlist.cfg` in Notepad. Put one game on each line:

  ```
  FortniteClient-Win64-Shipping.exe 8000
  DOOMEternalx64vk.exe 4000
  My Game With Spaces.exe 2000
  ```

  Names aren't case-sensitive. The rate can be 125, 250, 500, 1000, 2000, 4000 or 8000 Hz; if you leave it out, the game gets 8000. A line starting with `#` is a comment. Changes apply within 3 seconds of saving, with no restart. If several listed games are running, the highest rate wins.
- **Start with Windows**: turns autostart on or off.
- **Quit**

Config lives in `%APPDATA%\razerautopollingrate\cfg\`, the same folder the original app used, so an existing game list carries over.

## Supported devices

HyperPolling Wireless Dongle, DeathAdder V3 / V3 Pro / V3 HyperSpeed, DeathAdder V4 Pro, Viper V3 Pro, Viper V4 Pro, Viper Mini SE and Mouse Dock Pro. Tested on a DeathAdder V3 Pro with the HyperPolling dongle.

Rate changes made in Synapse get overwritten, and Synapse won't show the new rate.

## Build

```
cargo build --release
```

To release a new version, push a tag (`git tag v2.0.0 && git push --tags`). GitHub Actions then builds the exe and attaches it to a GitHub Release.

Hardware checks (with the mouse connected):

```
cargo test --release -- --ignored --nocapture probe        # read rate + battery
cargo test --release -- --ignored --nocapture probe_write  # set 8000 Hz, then restore
```
