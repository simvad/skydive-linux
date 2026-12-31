# Contributing to Skydive Linux

## Building and testing

`cargo test` needs no desktop, graphics card or speech model. On Debian or Ubuntu (see [`.github/workflows/test.yml`](.github/workflows/test.yml) for what CI installs):

```sh
sudo apt install build-essential cmake ninja-build pkg-config git curl \
  libgtk-3-dev libwebkit2gtk-4.1-dev libatspi2.0-dev \
  libxkbcommon0 libgtk-layer-shell0 libwayland-dev desktop-file-utils
./tools/setup-voice --libs-only
cargo test --locked
```

`build.rs` links the static `whisper.cpp` libraries in `build/whisper/`; they are used again unless you pass `--force`. The speech model is named, with its checksum, in `speech-model.sha256` and nowhere else.

The tests of a single module: `cargo test --bin skydive-linux hearing::tests`. The one in `tests/desktop.rs` needs a private screen:

```sh
env GDK_BACKEND=x11 XDG_SESSION_TYPE=x11 SKYDIVE_ISOLATED=1 \
  xvfb-run -a dbus-run-session -- cargo test --locked --release --test desktop -- --ignored
```

## Repository Architecture

Skydive Linux is a native Rust binary crate (`Cargo.toml` / `src/main.rs`) paired with lightweight WebKitGTK UI pages (`ui/`) and shell packaging scripts (`tools/`):

- **Core assistant & CLI (`src/`):**
  - `src/main.rs`: Entry point and CLI flags (`--mcp`, `--doctor`, `--plan`, `--wav`, `--demo`, `--settings`, `--version`).
  - `src/agent.rs`: Observe → act → observe loop, approval rules (per category, and always for terminals), pace, and persistent instructions.
  - `src/fast.rs` & `src/commands.rs`: Instant local command planner (apps, sites, search, media, window management, arithmetic) that executes without calling an LLM.
  - `src/config.rs` & `src/secrets.rs`: TOML config loading/saving, provider presets, model capability detection, and Secret Service keyring access.
  - `src/decide.rs`: Optional second look at a step by a decision model (System One API); it can only add questions.
  - `src/redact.rs`: Redacts API keys, Bearer tokens, and URL credentials from logs/errors.
  - `src/llm.rs`, `src/chatgpt.rs`, `src/outside.rs`: OpenAI/Anthropic/OpenRouter/Google/Ollama clients, ChatGPT plan auth, and external ACP/MCP plan runners (Claude Code, Copilot, OpenCode, etc.).
  - `src/access.rs`, `src/at.rs`, `src/person.rs`, `src/theme.rs`: AT-SPI accessibility clicks/text entry, human input pause detection (`/dev/input`), and freedesktop portal theme watching.
  - `src/ui.rs`, `src/shell.rs`, `src/overlay.rs`, `src/tray.rs`: GTK layer-shell positioning, KWin background blur, pointer/highlight overlay, tray icon, and WebKitGTK bridge (`ui/`).
- **Desktop backends (`src/desktop/`):**
  - `src/desktop/mod.rs`: `DesktopController` facade selecting KWin, `plain` (X11 or wlroots), or the portal (GNOME).
  - `src/desktop/kwin.rs`, `src/desktop/kwin.js`, `src/desktop/wayland.rs`, `src/desktop/plain.rs`, `src/desktop/x11.rs`, `src/desktop/wlr.rs`, `src/desktop/hand.rs`, `src/desktop/clipboard.rs`: Compositor screenshot and input backends.
  - `src/desktop/keys.rs`, `src/desktop/keymap.rs`, `src/desktop/shortcuts.rs`: Evdev keycodes, X11 keysyms, xkbcommon layout stroke lookup, and Qt/KGlobalAccel shortcut parsing.
- **Voice & audio (`src/voice.rs`, `src/hearing.rs`, `src/tts.rs`, `src/sound.rs`):**
  - `src/voice.rs` & `src/ffi.rs`: Local `whisper.cpp` FFI, 80 Hz high-pass filter, silence trimming, PCM normalization, and WAV encoding/decoding.
  - `src/hearing.rs`: Fuzzy wake-word matching (`after_name`), spoken stop/confirm/cancel recognition (`said`), and Whisper hallucination filtering (`is_noise`).
  - `src/sound.rs`: Speaker-aware audio ducking via `pactl` JSON (ignores headsets, muted/suspended sinks, and dummy speech-dispatcher streams).
  - `src/tts.rs`: Non-blocking Piper ONNX / `spd-say` speech output.
- **MCP server (`src/mcp.rs`):**
  - Minimal stdio JSON-RPC 2.0 server (`skydive-linux --mcp`) exposing `observe_screen`, `desktop_act`, `task_status`, and `stop_task`.
- **Tests, tools & docs:**
  - `tests/desktop.rs`: Isolated Xvfb/AT-SPI integration fixture.
  - `tests/session KIND COMMAND`: A private desktop (Xfce's, MATE's, Cinnamon's, i3, Sway, KWin, GNOME in a container…) to run a command in. `tests/every-desktop` uses the hands and eyes there, `tests/states` what the cloud and the arrow show, `tests/whole-program` the whole program with a played model:

    ```sh
    tests/session xfwm4 tests/every-desktop "$PWD/target/debug/skydive-linux" x11
    tests/session xfwm4 tests/whole-program "$PWD/target/debug/skydive-linux"
    ```
  - `tools/`: Voice setup (`setup-voice`, supporting `--libs-only` and `--force`), user install (`install-user`), packaging (`build-deb`, `build-rpm`, `build-tar`, all of them with `build-all` in the container of `packaging/build.Dockerfile`), and asset generators.
  - `docs/`: Demo media.

## Pull Request Standards

- **Target branch:** Open all pull requests against `main`.
- **Single focused topic:** Keep each PR scoped to one bug fix, test suite, feature, or documentation improvement.
- **Tests required:** Add or update headless unit tests in `src/` for behavioral changes and confirm `cargo test --locked` passes.
- **Commit style:** Use clear conventional prefixes (`fix:`, `feat:`, `test:`, `docs:`, `chore:`) and reference the issue (`Fixes #123`).
- **Privacy & security:** Never include personal paths, tokens, or screenshots with credentials. Do not disclose security vulnerabilities in public issues or PRs — follow [`SECURITY.md`](SECURITY.md).
