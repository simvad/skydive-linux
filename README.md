[![Skydive lands on Linux: a penguin comes down under a parachute that is the cloud of Skydive. Opens the film](docs/demo-preview.webp)](docs/demo.mp4)

<div align="center">

# Skydive Linux

**A native, local-voice desktop assistant for Linux: Plasma, GNOME, Xfce, Cinnamon, MATE, Sway and more.**

Tell your Linux desktop what to do, by voice or by typing. Skydive sits as a lit cloud at the top of your screen, listens while you talk to it, and sends its own black arrow to press what you asked while keeping your mouse where it is.

[Watch the film](docs/demo.mp4) (40 seconds, with sound)

</div>

> A fork of [omerdeb/skydive-linux](https://github.com/omerdeb/skydive-linux), in English only and made for ordinary laptops. What is different:
>
> - **English throughout**: the interface, the commands, the instructions to the model and the code.
> - **A small speech model on the processor**: Whisper `base.en` (82 MB) instead of `large-v3-turbo` (574 MB) on a Vulkan graphics card. Speak English to it.
> - **Typing into a terminal or a launcher is asked about**, with the exact text, as a terminal command always was. So are the shortcuts of the desktop itself.
> - **Stopping a command stops all it started**, the lock screens of Sway and its kind are noticed, and only installed apps are opened without asking.
> - **Claude Code is the first choice**, so a Claude plan is enough and no key is needed.

![Skydive on KDE Plasma, filling in the highest price on a page of used cars with its own arrow](docs/bar.png)

## It asks before what you cannot take back

![Skydive asks before it sends a message to the seller of a car](docs/confirmation.png)

Before it sends, pays or deletes, it stops. The card says what it is about to do and which button it will press, and the button is ringed in red. **Confirm** with a click, or say "Skydive, confirm" where that is allowed; **Cancel**, or no answer in a minute, is a no. You choose in Settings what it asks about.

## Things to ask for

- "Find me a clean car under ten thousand and write to the seller."
- "Add my passport and the charger to the packing list."
- "Open my holiday folder and put it on the left half."
- "Turn the music down and open the weather."
- "Where do I change the wallpaper? Show me."

On other desktops:

| GNOME | Xfce | Cinnamon |
| --- | --- | --- |
| ![Writing into a letter on GNOME](docs/gnome.png) | ![The bar with a request on Xfce](docs/xfce.png) | ![Opening a folder on Cinnamon](docs/cinnamon.png) |

## Why Skydive Linux?

| | Skydive Linux | Generic desktop / browser agents |
| --- | --- | --- |
| **Voice recognition** | Local Whisper `base.en` on the processor; speaker-aware ducking (ignores headsets and dummy sinks) | Cloud-only speech APIs or text-only |
| **Mouse handling** | AT-SPI accessibility clicks first; borrows the cursor briefly only when needed; pauses the instant you click or type | Hijacks and moves your physical cursor |
| **Window blur & UI** | Native GTK layer-shell + real KWin blur (`org_kde_kwin_blur_manager`) + floating cloud and arrow | Electron overlays or terminal windows |
| **Speed & local commands** | Native input on every desktop (KWin, wlroots, X11, portal); apps, sites, search, media, volume, windows and sums run instantly without an LLM | Sends every action through a slow model loop |
| **AI providers** | BYO API key (OpenRouter, OpenAI, Anthropic, Google, Ollama, custom) or existing subscription plans (ChatGPT, Claude Code, Copilot, Kimi, Grok, Mistral, Qwen, OpenCode) | Locked to one vendor or API billing only |
| **Privacy & license** | Password fields in the window in front blacked out; voice stays on your computer unless you choose to send it; conversation kept in memory only; Apache-2.0 | Closed-source or telemetry-heavy |

## What it does

- **One shortcut, ongoing conversation.** Press `Ctrl+Alt+Space` to open listening (or typing, if you choose it in Settings). It goes on listening for 30 seconds after each answer; Settings has other lengths, also until you close it. Hold the shortcut to speak one request and let go to send. Say something new while it works to redirect it, or say "stop", "cancel", or "confirm". You can also enable wake-word calling by name.
- **Simple things at once.** Opening an app or a site, searching, media keys, volume, windows and sums need no model and no key.
- **The rest with the model you choose.** OpenRouter, OpenAI, Anthropic, Google, Ollama, any compatible address, or your existing subscription plan. It gets the screen and the names and places of the buttons on it.
- **Your voice stays here.** Whisper `base.en` runs on the processor, with no graphics card. It is loaded when you speak and let go after five idle minutes (or kept warm if you prefer). Media playback on speakers lowers while you speak and comes back afterwards; headset and dummy streams are ignored during follow-up listening.
- **Your mouse stays yours.** Buttons and empty fields are pressed through accessibility (AT-SPI) without touching your cursor. Where only the mouse works, it borrows the pointer briefly and puts it back. (On GNOME it cannot be put back: GNOME does not say where it was.)
- **You are in charge.** Pick individually what it asks about before acting (sending, paying, deleting, trash, closing, copying, system, passwords). Terminal commands, and typing into a terminal or a launcher, are always asked about. A click or a key of yours pauses it until you let go; pressing `Esc` twice, or the shortcut, stops it.
- **A second look, if you want one.** The words of each step are always checked. A small decision model you run yourself, such as [MOBIUS-1 Flash](https://huggingface.co/vllm-sr/mobius-1-flash-INT4), can also look at the place about to be pressed, so a send button that is only an icon is asked about too. See [Decision model](#decision-model).
- **You see how it goes at a glance.** The cloud and the arrow show whether it listens, thinks, works, waits for you, could not do it or is done. The arrow leaves a trail, and says beside it what it is doing.

  ![Listening: waves that follow your voice. Thinking: light passes over the cloud. Working: the arrow is out. Paused: amber. It did not work: one shake and why. Done: a green tick](docs/states.png)
- **Three ways of working, pace and rules.** Do it, show me where to press (with a red hand-drawn mark), or preview only. Choose pace (deliberate, balanced, fast), typing or paste-only, step limit, and persistent instructions in Settings.
- **Real blurred glass.** On KDE Plasma, KWin blurs the background behind the status pill, bar and confirmation card.
- **More than one monitor.** It opens on your main one; pull the cloud to another and it stays there. Say "do it on the right monitor" and it works there, and takes the window along. (On GNOME it works on the one you shared.)
- **MCP.** `skydive-linux --mcp` gives the same eyes and hands to other AI tools. The cloud and the arrow show each step, and you can stop it there. The question before sending or deleting is not asked here: that is up to the tool that uses it. Typing into a terminal or a launcher is refused.

![Showing where to press: a hand-drawn red ring around the button](docs/guide.png)

![The first page of Settings, with Continue with ChatGPT](docs/settings.png)

## Install

This fork has no packages of its own. [Build it](#build); `./tools/install-user` then puts it in your home folder, without root.

Start **Skydive Linux** from the menu. With [Claude Code](https://code.claude.com/docs) signed in there is nothing to set up. Another plan or an API key is chosen in Settings, and kept in the keyring of the system.

### With a plan you already have

| Plan | What to install | How to sign in |
| --- | --- | --- |
| ChatGPT Plus, Pro | nothing | the button in Settings |
| Claude Pro, Max | [Claude Code](https://code.claude.com/docs) | `claude auth login` |
| GitHub Copilot | [Copilot CLI](https://docs.github.com/copilot/how-tos/copilot-cli) | `copilot login` |
| Kimi | [Kimi Code](https://www.kimi.com/code) | `kimi login` |
| SuperGrok | Grok CLI | `grok login` |
| Mistral Le Chat | Mistral Vibe | `vibe` |
| Qwen | Qwen Code | `qwen` |
| GLM Coding Plan, MiniMax and others | [OpenCode](https://opencode.ai) | `opencode auth login` |

Apart from ChatGPT, Skydive runs the program of who sells the plan, with your own sign-in, and gives it the screen, the mouse and the keyboard. Any other program that speaks the [Agent Client Protocol](https://agentclientprotocol.com) works too: choose **Another program** and write its command. Tried so far: Claude Code and OpenCode. The others are written from their documentation.

Google AI Pro and Ultra are not in the list: Google does not allow their use from other apps. Gemini works with an API key. Whether your plan covers this kind of use is between you and who sells it, and their terms change.

For Skydive to notice your mouse and keyboard, your user must be able to read `/dev/input` (`sudo usermod -aG input $USER`, then sign in again). Any program you run can then read them too. Without it, `Esc` and the shortcut still stop it.

## Build

```sh
sudo apt install build-essential cmake ninja-build git curl pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev libatspi2.0-dev libwayland-dev desktop-file-utils
sudo apt install libgtk-layer-shell0 pulseaudio-utils at-spi2-core   # what it needs to run
git clone https://github.com/simvad/skydive-linux && cd skydive-linux
./tools/setup-voice    # whisper.cpp and the speech model, 82 MB
cargo test --release
cargo build --release
./tools/install-user   # or ./tools/build-deb, build-rpm, build-tar
```

## How it works

| | |
| --- | --- |
| `src/ui.rs` | The state of the cloud, the status pill, the bar, the answer and Settings. The pages in `ui/` only draw it. |
| `src/shell.rs` | Windows over all others, with layer-shell or X11, and KWin background blur (`org_kde_kwin_blur_manager`). |
| `src/overlay.rs` | Its arrow, on the way from the cloud and back, and the red mark around what you are shown or asked about. |
| `src/agent.rs` | The loop: look, act, look again. Also per-category approvals, pace and persistent instructions. |
| `src/fast.rs` | What is certain enough to do without a model. |
| `src/chatgpt.rs` | Sign in with ChatGPT, and the requests that go to the plan. |
| `src/outside.rs` | Runs the program of a plan, and gives it the tools over MCP. |
| `src/desktop/` | The hands and the eyes: KWin on Plasma, the wlroots protocols on Sway and its kind, the portals on GNOME, X11 itself elsewhere. |
| `src/access.rs` | Pressing buttons and filling empty fields through AT-SPI, without moving your mouse. |
| `src/voice.rs` | The microphone and Whisper. |
| `src/hearing.rs` | Wake-word detection and spoken commands ("stop", "cancel", "confirm"). |
| `src/sound.rs` | Lowers speaker playback while you speak and restores it afterwards; ignores headsets and dummy streams. |
| `src/person.rs` | Notices the person. It learns that a key was pressed, never which one, apart from `Esc`. |

On Plasma, Skydive needs no permission window: KWin grants the input and screenshot interfaces to the program named in the installed desktop file.

## Decision model

Optional, and off until you give an address in **Settings > Confirmations**. Any server that speaks the System One API (`POST /v1/systemone`) and reads pictures will do. For MOBIUS-1 Flash, its makers give this command and advise a 12 GB graphics card for the INT4 version:

```sh
vllm-sr serve vllm-sr/mobius-1-flash-INT4 --engine --platform rocm   # or cuda
```

The address is then `http://localhost:8899`, and **Test** asks it one question.

- It is asked only about clicks and the keys that press something (Enter, Space, Delete), and only when the words of the step raised no question already.
- It can only add questions. Whatever Skydive asks about today, it still asks about.
- If it does not answer within six seconds, Skydive tells you and asks before that step.
- For a click it gets the part of the screen around the place, for a key the whole screen. Plain `http://` is accepted only for this computer.

It does not replace the main model: it answers questions, it does not plan steps. The tests run against a stand-in that answers as the documentation of the model says; the model itself has not been tried with Skydive yet. Reports are welcome.

## Privacy

What you ask and a picture of the screen go to your provider, only when you ask for something the computer cannot do by itself. If you turned on a [decision model](#decision-model), a picture of the place to press goes to that address too. Password fields in the window in front are blacked out, as far as they can be recognised, and Skydive does not type in them. The conversation is kept in memory only. See [SECURITY.md](SECURITY.md).

## Where it works

| Desktop | Seeing, clicking, typing | Shortcut |
| --- | --- | --- |
| KDE Plasma, Wayland | without asking | by itself |
| GNOME 46 and newer, Wayland | GNOME asks you to share the screen: turn on **Allow Remote Interaction** too | GNOME 48 and newer asks once; before that it is added to your keyboard settings |
| Sway | without asking | by itself, while it runs |
| labwc | without asking; it does not know where the windows are | add `skydive-linux --talk` to the keys in your settings |
| Xfce, Cinnamon, MATE, Openbox, i3 and others on X11 | without asking | by itself |

Every row was tried by the original project, from the shortcut (or `--talk`) to the last letter written, in private sessions on virtual screens ([`tests/session`](tests/session)). This fork is used on Sway.

The blur behind the glass is KWin's; elsewhere the panels are simply darker. While your desktop asks for a password or is locked, Skydive does nothing. If something does not work, `skydive-linux --doctor` says what it found.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for the map of the code. What is not about this fork is better sent to [the original](https://github.com/omerdeb/skydive-linux).

## Credits

Skydive Linux is the work of [omerdeb and its contributors](https://github.com/omerdeb/skydive-linux/graphs/contributors). The cloud, dart, app icon and black pointer in `assets/` are drawn by `tools/draw-mark`. The pictures of the desktops are of the real program in private sessions; the page of used cars was made for them, and its cars and the penguin are generated pictures. What the film is made of, and whose the wind in it is, is in [NOTICE](NOTICE). The settings layout and the KWin approach started from [Versailles](https://github.com/graseeel/Versailles). Everything else that is not ours is in [NOTICE](NOTICE). Independent project, not affiliated with OpenAI or Skydive. [Apache-2.0](LICENSE)
