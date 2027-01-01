# Known limitations

Honest status as of this version. Items marked **untested on hardware** compile for Windows and are covered by logic tests, but have not yet been run on a physical Windows PC by the developer.

## Verification status

- **Not yet run on real Windows hardware.** The Windows layer (capture, SendInput, waveIn/waveOut, UI Automation, layered windows, tray, hotkeys, Credential Manager, SAPI) cross-compiles cleanly and CI runs `--selftest` on a GitHub Windows runner, but end-to-end voice and computer use need a real PC with a microphone. Since 0.7.0 the app has also been started under Wine 9.0 up to its Settings window. Wine is not Windows.
- **No live Claude or Deepgram calls were made** during development (no keys in the build environment). TLS, the SSE path, the WebSocket handshake and proxy tunnelling were verified against the real endpoints with an invalid key (HTTP 401 / WebSocket 401). Request shapes follow the current API documentation and are unit tested.
- **No latency, CPU or cost numbers from target hardware exist yet.** See [BENCHMARKS.md](BENCHMARKS.md) for what was measured and how to measure the rest.

## Research and replies (0.7.0)

- Web search, private thinking and the new reply style have only been tested with scripted model answers. How often Glide searches, how good its research is and how much the thinking slows the first answer need a run with a real key.
- Pages behind a login, or built entirely by scripts, cannot be read in the background; Glide has to open them on screen.
- The conversation is kept in memory only and starts empty after a restart.

## Screen canvas and observation

See [CANVAS.md](CANVAS.md#limitations). In short: untested on real Windows hardware; Claude's annotation placement and game judging unmeasured; local tracking is simple template matching.

## Incremental intents

Experimental and off by default. Only a whitelist of open/switch commands is ever speculated; a late correction makes the wrong app flash open before it is undone; undo relies on window titles and may leave something open; accuracy on real speech is unmeasured. See [INCREMENTAL_REPORT.md](INCREMENTAL_REPORT.md).

## Screenshot deltas

Experimental and off by default; model reliability with partial screenshots is unmeasured. See [DELTA_REPORT.md](DELTA_REPORT.md).

## On-screen replies and wake word

- The pen animation and the on-screen reply have been checked in the scripted preview (same renderer and animator) and in unit tests, not yet on a real Windows desktop. Frame cost on Core Duo-class hardware is unmeasured; `--selftest` reports it.
- The wake word is checked on the transcript, not by an on-device keyword spotter: any speech near the microphone is streamed to Deepgram (and billed) before Glide knows whether it was called, unless speech is recognised on this PC.
- Speaking during a task pauses it until the words are transcribed (usually well under a second after you stop). Whether unclear speech was meant for Glide is decided by Claude, which costs a model request.
- Rock-paper-scissors works through observation updates (about one per second while hands move): a very quick throw can fall between updates, and judging hands depends on how clearly the camera shows them. Not yet tried with a real camera.
- There is no macOS build; the Alt+C hotkey is Windows-only (Option+C would be the natural equivalent on a Mac).
- Background brightness for ink colour is sampled once when an element is written; if the content behind it changes later, the ink does not re-adapt until the element is rewritten.

## Platform

- Windows 10 or 11 only. Current Rust toolchains no longer target Windows 7/8, and Glide uses Windows 10 APIs (Per-Monitor-V2 DPI, `GetDpiForWindow`).
- Hiding the HUD from screenshots needs Windows 10 version 2004 or later. On older builds the HUD can appear in screenshots; the system prompt tells Claude to ignore it.
- Desktop Duplication does not support rotated outputs in this implementation; Glide falls back to GDI for those.
- Elevated (administrator) windows cannot be controlled, by design.
- The model sees one monitor at a time (the one with the foreground window).

## Voice

- Default VAD is energy-based. Silero VAD is not bundled yet: ONNX Runtime builds are a poor fit for pre-AVX CPUs, and a pure-Rust Silero port (e.g. via `tract`) is future work behind the existing `Vad` trait.
- Echo handling is gating, not acoustic echo cancellation: while Glide speaks, an interruption must be clearly louder than the learned speaker-to-mic echo. With loud speakers and a laptop mic, barge-in may need a raised voice; headphones make it instant.
- **On-device speech (0.8.0)** is English only and less accurate than Deepgram, mostly on names ("The Weeknd" came out as "the wing"). Measured in the Linux build container on 48 synthesised commands and 11 short clips of real speech: about 5% of words wrong. One-word commands: 43 of 45 right. It has not been tried with a real microphone, accents or background noise.
- It needs about 80 MB of memory while in use and lets go of it after five minutes. CPUs without AVX and 32-bit Windows recognise the sentence after you stop instead of while you talk; `--selftest` reports how long that takes.
- When the connection dies without an error, the first request waits about 2 seconds after you stop before the PC takes over. Requests that need Claude still need the internet.
- Deepgram pricing in the cost estimate is a configurable default (`pricing` in config.json); check it against current Deepgram pricing.

## Agent

- Each request re-uploads up to three screenshots (about 300-450 KB at the default JPEG budget). On a slow uplink this dominates latency. The experimental delta pipeline reduces this (see DELTA_REPORT.md); the Messages API threads beta (send only new messages) is another option.
- UI Automation is used for safety checks and password redaction, not for element-based actions; actions are coordinate-based through the computer-use toolset.
- `open` falls back to typing into Start-menu search when an app name is not registered; Claude is told to verify the result.
- Keyword safety checks rely on accessible names, which pages control; they can only add confirmations, never skip one, and they are a backstop to the model's own `confirm_action`.
