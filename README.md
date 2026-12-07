# ASCII viewer

A media viewer that plays video and images in ASCII art.

## Downloads

Choose the version you want to download directly:

* **[Download Terminal Version (`ascii_player.exe`)](https://github.com)** — Renders and plays the ASCII video directly inside your terminal.
* **[Download GUI Version (`ascii_player_gui.exe`)](https://github.com)** — Displays the ASCII video in a separate dedicated window for smoother, faster playback.

## Building from Source

### Prerequisites

To compile the project yourself, the following tools must be installed and available on your system `PATH`:

* **Rust / Cargo** — Required to build the source code.
* **`ffmpeg`** & **`ffprobe`** — Required to decode video, audio, and image files.
* **`yt-dlp`** — Required only if you want to play media directly from URLs.

### Compilation

To build both the terminal and GUI versions:
```bash
cargo build --release
```
* `target/release/ascii_player` (`.exe` on Windows) — Terminal version
* `target/release/ascii_player_gui` (`.exe` on Windows) — Window version

To build only the terminal version (skips the window library):
```bash
cargo build --release --no-default-features
```
