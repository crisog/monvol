# MonVol

A native macOS Liquid Glass volume overlay and menu bar controller for external DisplayPort and HDMI monitors on Apple Silicon, built with [Rune](https://github.com/anomalyco/rune) and DDC/CI.

Control monitor speakers with your Mac's `F10`–`F12` volume keys, sync multiple external displays in lockstep, and release GPU memory whenever the overlay hides.

<p align="center">
  <img src="demo/strip.png" alt="MonVol HUD filmstrip showing mute, unmute, and spring-animated slider scrub" width="100%">
</p>

<p align="center">
  <img src="demo/synced.png" alt="Dual-monitor lockstep synced pill" width="49%">
  <img src="demo/muted.png" alt="Muted state pill" width="49%">
</p>
<p align="center">
  <img src="demo/hovered.png" alt="Interactive hovered slider knob" width="49%">
  <img src="demo/light.png" alt="Light appearance pill" width="49%">
</p>

```rust
let card = el()
    .key("hud-card")
    .hit()
    .absolute(SHADOW_MARGIN, SHADOW_MARGIN)
    .size(CARD_W, CARD_H)
    .radius(CARD_RADIUS)
    .continuous_corners()
    .box_shadow(Shadow::core_animation(0.0, 0.5, 1.5, BLACK.alpha(0.28)))
    .box_shadow(Shadow::core_animation(0.0, 10.0, 22.0, BLACK.alpha(0.32)))
    .system_material(SystemMaterial::Glass)
    .on_hover_change(on_card_hover)
    .child(frosted);
```

## Install and run

Requires macOS on Apple Silicon (Liquid Glass `NSGlassEffectView` on macOS 26+, native popover fallback on macOS 14–15) and Rust `1.99.1` (pinned in [`rust-toolchain.toml`](rust-toolchain.toml) to match Rune).

```sh
git clone https://github.com/crisog/monvol.git
cd monvol
./scripts/bundle-macos.sh
open -a /Applications/MonVol.app
```

On first launch, macOS prompts for **Accessibility** permission so MonVol can intercept `F10`/`F11`/`F12` hardware volume keys. Grant permission once in **System Settings > Privacy & Security > Accessibility**; the event tap attaches automatically within two seconds with no restart.

To inspect detected displays, DDC/CI volumes, and CoreAudio routing from the terminal:

```sh
/Applications/MonVol.app/Contents/MacOS/monvol --probe
```

## Controls

| Input | Action |
| --- | --- |
| `F11` / `F12` / `F10` | Volume down / up / mute on external DDC monitors (passes through to macOS on built-in speakers and USB DACs) |
| `Option+Up` / `Option+Down` | Volume up / down (works without Accessibility permission) |
| `Option+M` | Toggle mute |
| `Option+Shift+V` | Show the interactive Liquid Glass HUD on demand |

The menu bar icon exposes live volume status, one-click **Audio Output** switching, **Show Overlay on Volume Keys** (off by default if your monitor already shows its own OSD), **Sync All External Monitors** (on by default), and **Hide HUD in Screen Recordings** (`exclude_from_capture`). Preferences persist atomically to `~/Library/Application Support/dev.monvol.app/prefs.conf`.

## How it works

- **Hardware DDC/CI over `IOAVService`:** Reads and writes `VCP 0x62` (Audio Speaker Volume) through a single serialized I2C worker ([`src/macos/ddc.rs`](src/macos/ddc.rs)). Rapid key repeats and drags coalesce to the latest target per display bus, and mute writes `0` while saving the prior volume to avoid firmware polarity quirks on `VCP 0x8D`.
- **Exact dual-monitor and Multi-Output routing:** Maps each CoreAudio device UID to its `DCPAVAudioDriver(iop-dcpextN-nub)` bus and `IOMobileFramebuffer` serial ([`src/macos/audio.rs`](src/macos/audio.rs)), including active sub-devices inside macOS Aggregate / Multi-Output Devices (`kAudioAggregateDevicePropertyActiveSubDeviceList`).
- **Scoped media-key interception:** Installs a `kCGSessionEventTap` for `NX_SYSDEFINED` auxiliary control buttons ([`src/macos/media_keys.rs`](src/macos/media_keys.rs)) that swallows volume keys only when the current default output is a non-CoreAudio external display.
- **Native GPU overlay with zero idle surface cost:** Builds on Rune's `direct-metal`, `text-system`, `desktop-shell`, and `accessibility` features with `OverlaySpec::release_gpu_when_hidden()`, releasing Metal surfaces whenever the pill hides.

## Layout

```text
src/
├── main.rs            # Entrypoint, CLI (--probe / headless), Rune App + Overlay wiring
├── controller.rs      # Display state, lockstep sync, auto-hide timer
├── hud.rs             # Pure Rune Liquid Glass view, cached SVG paths, headless scenes
├── tray.rs            # Menu bar tray model and cached 2x template icons
├── protocol.rs        # Pure DDC/CI packet codec, bus parser, VolumeState
├── prefs.rs           # Atomic preferences store
└── macos/
    ├── mod.rs         # CoreFoundation / IOKit RAII wrappers
    ├── ddc.rs         # Serialized IOAVService I2C worker
    ├── audio.rs       # CoreAudio enumeration, switching, and hot-plug watcher
    └── media_keys.rs  # CGEventTap and AXIsProcessTrustedWithOptions prompt
```

## Verify headlessly

MonVol compiles without Rune's devtools by default. Enable the `tooling` feature to run headless PNG snapshots, element-tree dumps, and scripted interaction tests against the production HUD view:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo run --features tooling -- --scene synced --scale 2 --snap target/synced.png
cargo run --features tooling -- --scene default --script scripts/interact.json --frames 65 --every 12 --cols 3 --strip target/strip.png
```

## License

MIT. See [`LICENSE`](LICENSE).
