# Glide by Yune

A Windows-native, real-time voice and vision companion from Eris Labs. Talk to it; it sees your screen and operates your computer with the mouse and keyboard, and it stays out of the way when you are not using it.

![HUD states: listening, thinking, acting, speaking, confirming, muted](docs/images/hud-states.png)

Glide is built for old hardware. The PC only does perception (microphone, voice detection, screen change detection), audio, the HUD and input; Claude does the thinking in the cloud. It is one 4.4 MB executable (plus a 37 MB speech model for working offline) with no runtime to install, no Electron, no GPU requirement and no AVX requirement.

## Install

1. Download `GlideSetup-<version>.exe` from the releases page. It installs per user (no administrator rights) and picks the 64-bit or 32-bit build automatically. Portable zips are also produced.
2. Start Glide. On first launch the Settings window opens:
   - **Anthropic API key**: required. Create one in the Claude Console.
   - **Deepgram API key**: recommended for voice (the most accurate speech-to-text, and the Aura voice). Without it Glide recognises English speech on your PC, and speaks with the built-in Windows voices.
   Keys are stored in Windows Credential Manager, never in a file. For development, `ANTHROPIC_API_KEY` and `DEEPGRAM_API_KEY` environment variables also work.

Requirements: Windows 10 or 11, x64 or x86. A microphone for voice.

## Use

| Action | How |
|---|---|
| Talk | `Alt+C`, or click the Glide mark |
| Stop everything (emergency stop) | `Ctrl+Alt+Esc` (falls back to `Pause` if another app owns it), or the round stop button |
| Mute the microphone | `Ctrl+Alt+M` |
| Type instead of talk | Tray icon or right-click the mark, then "Type a request..." |
| History | Click the caption, or the tray menu |
| Move the HUD | Drag the mark |
| Remove Glide's drawings | Ask, or tray menu, then "Clear screen drawings" |

Glide **writes its replies on screen** under the mark, with a pen, instead of speaking them (Settings, Replies: written, spoken, or both). Everything it draws is written on the same way. See [docs/REPLIES.md](docs/REPLIES.md).

![Reply written under the mark](docs/images/pen-reply.gif)

Glide uses Windows' default microphone. If the default is not a microphone (Line In, Stereo Mix), it uses a real one that is connected. To choose yourself: Settings, **Microphone**.

Listening modes (Settings):

- **Conversation** (default): the hotkey opens the mic; after Glide answers it keeps listening for a follow-up for 8 seconds, then the mic closes.
- **Push to talk**: hold the hotkey while speaking.
- **Say "Glide" to talk**: the mic stays open; only requests that start with "Glide, ..." are acted on (plus quick follow-ups). Speech is checked for the name after transcription, so speech near the mic does go to Deepgram (unless speech is recognised on this PC).
- **Always listening (every word)**: the mic stays open, but nothing is sent anywhere until the local voice detector hears speech.

Interrupt any time: start speaking while Glide works and it pauses at once and listens. If you say something to it, it acts on that ("stop" stops it); if it was just noise or you were talking to someone else, it carries on.

Glide can also **draw on your screen**: text, labels, arrows, shapes, highlights, cards, counters, tables and scoreboards. With your permission it can **keep watching** for ongoing activities, for example keeping score in a game or keeping name labels on people in a video call. While it watches, the HUD says "Watching" and a thin frame surrounds the screen; the stop button or `Ctrl+Alt+Esc` ends it at once. See [docs/CANVAS.md](docs/CANVAS.md).

**Experimental** (off by default, Settings): Glide can start simple commands such as "open YouTube" while you are still talking, and fix things if you correct yourself ("open Spotify... actually, YouTube"). See [docs/INCREMENTAL_REPORT.md](docs/INCREMENTAL_REPORT.md).

**No internet?** If Deepgram can't be reached, even mid-sentence, Glide understands your speech on the PC instead (English only, using Telegram's TinyASR). Simple commands still work; anything that needs Claude waits for the connection. To always recognise speech on the PC, turn it on in Settings.

Simple requests ("open YouTube", "play The Weeknd on YouTube", "google the weather") run instantly on your PC; Claude only handles what is left (Settings: "Run simple commands instantly").

Glide asks before purchases, payments, bookings, sending messages, posting, deleting files, installing software or changing security settings. Answer "yes"/"no" out loud or click **Allow** / **Not now**. Settings, **Ask for permission**: always, once for each kind of action, or never. With "Never ask" it also sends, buys and deletes without checking with you first.

**Research:** "research the best power banks under $120" makes Glide search the web, read and compare pages in the background, and answer with its sources. Ask follow-ups any time: it remembers the last 30 exchanges and its notes until you close it. Web searches are run by Anthropic (about $0.01 each); an account owner can switch them off in the Claude Console, and Glide then uses the browser instead.

## What it costs when idle

Nothing. While idle there are no Claude calls, no Deepgram traffic, no screenshots and no background loops: every thread blocks on the kernel until an event arrives. In Always listening mode only the local voice detector runs (well under 1% of one core in the self-test).

## Privacy

- Screenshots and audio are processed in memory and never written to disk.
- Speech is streamed to Deepgram only between the moment you start talking and the end of your sentence. In "Say Glide" and "Always listening" modes that includes any speech near the microphone. With "Always recognise speech on this PC" on, speech is never sent to Deepgram.
- A screenshot is sent to Claude only when you make a request, when Glide is acting for you, or during observation mode that you approved, and only if the screen actually changed since the last one.
- Glide never opens your camera; it only sees a camera feed that is visible on screen.
- Glide's own drawings and HUD are excluded from screenshots.
- Focused password fields are blanked out of screenshots (via UI Automation, where the app exposes it).
- Glide's own HUD and cursor are excluded from screen capture.
- The local performance log (`%LOCALAPPDATA%\Glide\metrics.jsonl`) holds timings, token counts and costs only, no text. It can be turned off in Settings.

## Measure it on your PC

```bash
glide.exe --selftest
```

Measures capture, thumbnailing, JPEG encoding, voice detection, HUD rendering and UI Automation on your machine, without using the network, and writes `%LOCALAPPDATA%\Glide\selftest.txt`. During normal use, tray menu, then "Performance report" shows p50/p95 per stage, CPU and memory for the session, tokens and estimated cost per interaction.

## Build from source

```bash
cargo test --workspace
```

```bash
./scripts/package.sh
```

The second command cross-builds both Windows targets from Linux (needs `mingw-w64`, `nsis`, `zip`) and writes the installer and zips to `dist/`. On Windows, `cargo build --release -p glide-app` builds with MSVC. CI does both and runs the self-test on a real Windows runner.

## Repository layout

| Path | What |
|---|---|
| `crates/glide-core` | Platform-agnostic brain: agent loop, Claude protocol, context management, perception, VAD, safety, metrics |
| `crates/glide-hud` | Software-rendered HUD (tiny-skia + Hanken Grotesk) |
| `crates/glide-net` | Claude streaming client, Deepgram STT (WebSocket) and TTS (streaming HTTP), on-device STT |
| `crates/tinyasr` | Telegram's TinyASR, vendored unchanged; its English model is in `assets/speech` |
| `crates/glide-app` | The orchestrator and the Windows platform layer (`src/win/`) |
| `docs/` | [Architecture](docs/ARCHITECTURE.md), [screen canvas](docs/CANVAS.md), [screenshot delta report](docs/DELTA_REPORT.md), [incremental intents report](docs/INCREMENTAL_REPORT.md), [limitations](docs/LIMITATIONS.md), [benchmarks](docs/BENCHMARKS.md) |

The core, HUD and network crates have no Windows dependency.

## License

Glide is licensed under the [Apache License 2.0](LICENSE). The names "Glide by Yune", "Yune" and "Eris Labs" are not part of that license.

It includes work by others: [speech recognition and voice detection](LICENSE-SPEECH.txt), the [Hanken Grotesk fonts](LICENSE-FONTS.txt) and [Rust packages](THIRD-PARTY-NOTICES.txt). The spoken test clips in `crates/glide-net/tests/speech` are a computer voice made with Flite.
