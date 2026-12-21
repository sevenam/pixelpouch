# pixelpouch

A desktop screenshot capture, library and editor app written in Rust ([egui](https://github.com/emilk/egui) on wgpu).

## Workspace layout

| Crate | Purpose |
| --- | --- |
| `pixelpouch-core` | Shared types, configuration and error type |
| `pixelpouch-capture` | Screen capture |
| `pixelpouch-library` | Screenshot library / storage |
| `pixelpouch-editor` | Image editing |
| `pixelpouch-app` | The desktop application binary (`pixelpouch`) |

## Building

Install Rust via [rustup](https://rustup.rs). The toolchain is pinned in `rust-toolchain.toml` and is installed automatically on first build.

```sh
cargo run -p pixelpouch-app          # debug build
cargo run -p pixelpouch-app --release
```

### Running

PixelPouch lives in the system tray (menu bar on macOS): closing the window keeps it running, and **Quit** is in the tray menu. Captures are started from the tray, the window, or global hotkeys (`Ctrl+Shift+4` region, `Ctrl+Shift+5` window, `Ctrl+Shift+3` full screen by default; change them under Settings). Only one PixelPouch runs at a time; launching it again brings the running one to the front.

```sh
pixelpouch                      # open the window (or focus the running one)
pixelpouch --hidden             # start in the tray (used for start at login)
pixelpouch --capture region     # or window, fullscreen; the running instance takes it
```

Global hotkeys use X11 key grabs on Linux. On Wayland, bind `pixelpouch --capture region` to a shortcut in your desktop settings instead.

### Linux dependencies

Debian/Ubuntu:

```sh
sudo apt install libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev \
  libxcb1-dev libxcb-randr0-dev libpipewire-0.3-dev libclang-dev libgbm-dev libegl1-mesa-dev libdrm-dev
```

## Checks

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
```

## Conventions

- Libraries return typed errors via `thiserror` (`pixelpouch_core::Error`); the binary uses `anyhow`.
- User settings are TOML in the platform config directory (`%APPDATA%\PixelPouch\config\settings.toml`, `~/Library/Application Support/PixelPouch/settings.toml`, `~/.config/pixelpouch/settings.toml`). A corrupt file is moved to `settings.toml.bak` and defaults are used.
- Logging uses `tracing`; set `RUST_LOG` (e.g. `RUST_LOG=debug`) to change verbosity.
- Rendering uses wgpu with DX12 on Windows (for fast startup). Set `WGPU_BACKEND` (e.g. `vulkan`, `gl`) to override.

## License

MIT — see [LICENSE](LICENSE).
