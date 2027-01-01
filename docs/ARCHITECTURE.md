# Glide architecture (0.5.9)

Glide by Yune (Eris Labs) is a Windows voice-and-vision computer-use agent.
You talk; it sees the screen, drives mouse and keyboard through Claude
Haiku 5.5, and answers by writing on screen (or speaking). It is built to
run on old PCs: no GPU, no AVX, no Electron, near-zero CPU while idle.

This document describes how the code is organised and how a request flows
through it, down to the threads, state machines, protocols and safety
checks. Design notes and measurements for individual features live in the
other files in `docs/` (linked where relevant).

---

## 1. Constraints that shaped the design

| Constraint | Consequence in the code |
|---|---|
| Old hardware, no GPU, no AVX | Software rendering (tiny-skia), scalar pixel code, x86-64/i686 SSE2 baseline, GDI capture fallback |
| No Electron, small footprint | Rust + raw Win32 (`windows` crate); single ~3 MB exe, system DLLs only |
| Zero idle use | Every loop blocks in the kernel (channel `recv`, `WaitForSingleObject`); no polling while idle; no audio sent while silent |
| Lowest latency | Work overlaps everywhere: screenshot while you talk, model starts before the final transcript, tools run while the model is still streaming |
| Safety | Model instructions + a local backstop that cannot be prompted away; explicit confirmation for consequential actions; untrusted screen text |
| Privacy | No screenshots, audio or transcripts stored; API keys in Windows Credential Manager; Glide's overlays excluded from capture |
| Testability | Everything that doesn't touch Windows lives in portable crates and is tested on Linux with fakes |

## 2. Repository layout

```
Glide/
├─ crates/
│  ├─ glide-core/   portable brain: agent loop, protocol, context, perception,
│  │                settling, safety, VAD, incremental intents, canvas model,
│  │                config, metrics, cost                        (~10.5k lines)
│  ├─ tinyasr/      Telegram's on-device speech recogniser (vendored)
│  ├─ glide-net/    transports: Claude HTTPS/SSE, Deepgram Flux + Nova
│  │                WebSockets, Aura TTS, tiny WebSocket client  (~1.4k lines)
│  ├─ glide-hud/    software renderer: HUD, mark, pills, pen animations,
│  │                canvas elements, agent cursor, text          (~2.8k lines)
│  └─ glide-app/    Windows app: orchestrator + win/ platform layer (~6.3k lines)
├─ installer/       NSIS script, icon, how-to texts
├─ scripts/         package.sh (cross-build + installer + zips), demo tooling
└─ docs/            this file and feature reports
```

Dependency direction: `glide-app → glide-net → glide-core` and
`glide-app → glide-hud → glide-core`. `glide-core` and `glide-hud` have no
OS dependencies. `glide-net` only needs sockets and TLS. Only
`glide-app/src/win/` calls Win32.

The seam between the orchestrator and the OS is a set of traits in
`glide-app/src/platform.rs`. Windows implements them in `win/`; the tests
implement them in memory.

| Trait | Responsibility |
|---|---|
| `Ui` | Mutate the HUD model, voice level, agent cursor, canvas ops, observation indicator |
| `Mic` | Start/stop 16 kHz mono capture; frames arrive as `Ev::Audio` |
| `Speaker` | Play PCM, report level, `mark` callbacks, instant stop |
| `LocalVoice` | Offline SAPI voice |
| `Services` | Create a `Desktop` and an `Llm` per task; connection prewarm; cache warm-up; metrics path |
| `Desktop` (core) | Capture, thumbnail, input, UI Automation lookups, open/switch windows, UI signals, clock |
| `Llm` (core) | Stream a request body, feeding raw bytes to a callback |

## 3. Process and threads

```
                 ┌──────────── UI thread (Win32 message loop) ───────────────┐
                 │ HUD window · agent-cursor window · canvas windows · tray   │
                 │ hotkeys · Settings / "Type a request" dialogs             │
                 └──────────▲─────────────────────────────┬──────────────────┘
                            │ HUD model + redraw msgs     │ Ev::Click/Stop/Typed/Config
 glide-mic ── Ev::Audio ──┐ │                             ▼
 glide-stt-bridge ─ Ev::Stt┤ ┌──────────────────────────────────────────────┐
 glide-agent ─ Ev::Agent ──┼►│ glide-orchestrator: ONE event loop that owns  │
 glide-precapture ─ Ev::Shot│ │ all interaction state (mode, STT session,     │
 glide-tts ─ Ev::TtsFirstAudio│ task generation, history, reply, canvas…)    │
 glide-speaker ─ Ev::SpeakerMark└──────────────────────────────────────────────┘
 observer ─ Ev::ObserveTick │          │ starts/stops/cancels everything
 spec actions ─ Ev::SpecDone┘          ▼
                    glide-flux (persistent Deepgram link) · glide-stt (Nova)
                    glide-local-stt (on-device recognition)
                    glide-cache-warm · UIA worker · prewarm threads
```

| Thread | Lifetime | Blocks on |
|---|---|---|
| UI | process | `GetMessageW` |
| `glide-orchestrator` | process | `Receiver<Ev>::recv` (or `recv_timeout` to the next timer) |
| `glide-mic` | mic open | `WaitForSingleObject` on the waveIn event |
| `glide-speaker` | process | its command channel and waveOut callbacks |
| `glide-tts` | process (recreated on config change) | its command channel, then HTTPS streaming |
| `glide-flux` | process, when Flux is the engine and a key exists | 5–50 ms socket reads |
| `glide-stt` | one Nova utterance | socket reads |
| `glide-stt-bridge` | one utterance | the STT session's event channel |
| `glide-agent` | one task | the Claude stream; **every action runs on this thread**, inside the stream callback, as soon as its tool call is complete; settling and follow-up screenshots also happen here |
| `glide-precapture` | one utterance | one screen capture at speech start |
| `glide-refresh` (0.5.7) | end of one utterance | a thumbnail check, and a re-capture only if the screen changed |
| `glide-observer` | observation mode only | thumbnail schedule |
| `glide-uia` | process | UI Automation requests, each with a timeout |
| `glide-spec`, `glide-spec-undo` | one speculative open/switch (or undo) each | shell calls |
| `glide-sapi` | process, if SAPI exists | offline voice |
| `glide-cache-warm` | one cache pre-warm (off by default) | one HTTPS request |

There is **no dedicated capture thread and no dedicated action thread**. Screenshots are taken by `glide-precapture` (once per utterance), `glide-refresh`, `glide-observer`, or inline on `glide-agent` (first screenshot when no fresh pre-capture exists, follow-up screenshots, settling thumbnails). Model actions execute on `glide-agent`; only speculative incremental intents run on their own threads.

All cross-thread communication goes through one crossbeam channel of `Ev`
into the orchestrator, plus a few shared atomics (generation counters,
busy flags, the voice level) and two mutex-guarded models (the HUD model
and the canvas).

## 4. The orchestrator

`glide-app/src/orchestrator.rs` is a single-threaded state machine. Its loop:

```
loop {
    deadline = min(follow_up_until, caption_clear_at, canvas_check_at,
                   spec_tick_at, deferred, reply_clear_at, force_end_at, stt_watch)
    ev = recv_timeout(deadline) or recv()       // sleeps when nothing is due
    match ev { Some(ev) => handle(ev), None => on_timer() }
}
```

### 4.1 Events (`Ev`)

| Event | From | Meaning |
|---|---|---|
| `Audio(Vec<i16>)` | mic | 20 ms of 16 kHz mono |
| `TalkPressed` / `TalkReleased` | hotkey | Alt+C (push-to-talk uses the release too) |
| `Stop`, `ToggleMute`, `Click(HitTarget)`, `Typed(String)`, `ClearCanvas` | UI | user input |
| `Stt(seq, SttEvent)` | bridge | `Connected`, `Partial`, `EagerEnd`, `Resumed`, `Done`, `Error`; events from old utterances (`seq`) are dropped |
| `Shot(seq, Shot)` | precapture | screenshot taken while the user spoke |
| `Agent(gen, AgentMsg)` | agent | `Phase`, `Text`, `Action`, `Confirm`, `Metric`, `Observe`, `Done`; stale generations ignored |
| `TtsFirstAudio(gen)`, `SpeakerMark(gen)` | TTS/speaker | first audible sample; queued speech finished |
| `ObserveTick`, `ObserveExpired` | observer | observation scheduling |
| `SpecDone`, `SpecUndone` | speculative actions | incremental intents finished or undone |
| `Prewarmed(Usage)` | cache warm-up | its token usage (for cost reporting) |
| `Config(Config, Keys)` | Settings | live reconfiguration |
| `Quit` | UI | shutdown |

### 4.2 Modes

```
         hotkey/click (open mic)               local VAD: speech start
 Idle ─────────────────────────► Ready ─────────────────────────► Hearing
  ▲                                ▲                                 │ local VAD speech end
  │ follow-up window ends          │ turn finished / nothing heard  │ (Flux: soft end; Nova: finalize)
  │                                │                                 ▼
  └──────────── Working ◄───────── final transcript ◄──────── Transcribing
                (agent and/or speaking; talking here pauses the task, §6.4)
```

- **Idle**: mic closed (or always-on and waiting).
- **Ready**: mic open, nothing heard yet.
- **Hearing**: speech in progress; audio streams to STT.
- **Transcribing**: user stopped; waiting for the final transcript. With Flux, audio keeps streaming so Flux can judge the end of turn itself.
- **Working**: a task is running and/or Glide is speaking.

### 4.3 Main state held

- **Speech:** mode, current STT session and its `seq`, whether the turn runs on Flux, the persistent `FluxLink`, local VAD + endpointer + echo gate, last partial transcript.
- **Task:** the generation counter (`Generation`) and current task generation, `task_running`, interruption flags, and a pending confirmation with its reply channel. Also history (last 12 exchanges, the user's words verbatim), the recent-requests ring for local recall, the "last request" (to join "…and play X" said after a pause), and "approved kinds" for Ask-once permissions.
- **Early start / incremental:** `early` (generation and words used), stashed result, speculative `Spec` (planner, stabilizer, running handles).
- **Output:** the reply shown under the mark (`reply_shown`, `reply_started`, `reply_clear_at`), chunker for TTS, canvas (shared with agent threads), observation state.
- **Timers:** follow-up window, caption clear, canvas expiry, speculative tick, deferred start, reply clear, the Flux end-of-turn fallback (`force_end_at`), the no-transcript safety net (`stt_watch`).
- **Metrics:** `Metrics` (in-memory p50/p95) and a per-interaction `Timeline` written to `metrics.jsonl`.

## 5. Voice input

### 5.1 Capture (`win/audio.rs`)

- `waveIn` at 16 kHz mono 16-bit, six 20 ms buffers, event-driven. It works on every Windows version and driver.
- The mic is opened only when needed: on the hotkey, during the follow-up window, or always in Always-listening mode.
- **Self-healing:** if no buffer completes for 1.5 s (PC slept, headset disconnected, default device changed), the device is closed and the current default reopened.

### 5.2 Local voice activity (`glide-core/src/vad.rs`)

- **`EnergyVad`:** an adaptive noise floor plus a zero-crossing check, a few multiply-adds per sample. The `Vad` trait allows a neural detector instead.
- **`Endpointer`:** hysteresis (on 0.6 / off 0.35), 3 frames (60 ms) to start, 180 ms minimum speech, a 400 ms pre-roll buffer, and an end-of-speech silence window. The window is 800 ms by default and is stretched by `end_of_turn_ms()` when the last word suggests more is coming ("and", "the", "play"…).
- **`EchoGate`:** while Glide is speaking, only sound clearly louder than the predicted echo of its own voice counts as the user interrupting (barge-in).
- Nothing is sent anywhere until the local VAD hears speech.

### 5.3 Speech-to-text

Two cloud engines ("Fast speech recognition" in Settings, on by default) and one on the PC.

**Deepgram Flux** (`glide-net/src/flux.rs`), the default:
- **One persistent WebSocket** to `wss://api.deepgram.com/v2/listen`, opened at launch: `flux-general-en`, linear16 16 kHz, `eot_threshold` 0.7, `eager_eot_threshold` 0.5, `eot_timeout_ms` 2000, numerals, up to 20 keyterms.
- **Turns:** `FluxLink::begin_turn()` returns an `SttSession` routed by turn id. Audio flows only between local speech start and Flux's EndOfTurn (never while idle), re-chunked to 80 ms frames.
- **Events:** `StartOfTurn`/`Update` → `Partial`, `EagerEndOfTurn` → `EagerEnd`, `TurnResumed` → `Resumed`, `EndOfTurn` → `Done` (with billed audio seconds).
- **Liveness counts only what the server sends.** A WebSocket ping goes out after 4 s without receiving anything; no reply within 4 s more means the link is dead, and it is replaced at once (backoff up to 8 s if the network is down). Writes time out after 3 s.
- **Abandoned turns** (the user restarted or stopped mid-turn): `ForceEndTurn` is sent, and late events of *that* turn (matched by Flux's `turn_index`) are dropped, for 3 s at most.
- **`finalize()`** flushes pending audio and sends `ForceEndTurn`. If no EndOfTurn arrives within 3 s, the link reconnects and the turn gets `Error`.
- `reset()` forces a reconnect. `alive()` reports whether the link's thread still runs; a dead link is replaced on the next utterance.

**Deepgram Nova-3** (`glide-net/src/stt.rs`):
- A new connection per utterance to `v1/listen`, with interim results, smart format and endpointing 300.
- Pre-roll and handshake-time audio are queued and flushed on connect.
- The local endpointer calls `finalize`; finals are accumulated and returned as `Done`.

**On this PC** (`glide-net/src/local.rs`, Telegram's TinyASR in `crates/tinyasr`, English):
- **Used when** the setting is on, there is no Deepgram key, the Flux link is down when speech starts, or the cloud engine fails mid-utterance.
- **Takeover:** the utterance's audio is kept in memory (`turn_audio`, at most 5 minutes). `local_takeover` replays it into the local engine under a new `stt_seq`, so late events of the failed session are ignored. If Flux has sent no words by the time the user stops, it waits 1.2 s instead of the usual 6 s.
- **Turn-taking is Nova's:** the local endpointer calls `finalize`. A new utterance replaces the previous one.
- **Words it expects:** "stop", "cancel", "mute", "undo", "no" and the user's keyterms. Never "yes", which approves actions.
- **One worker thread** (`glide-local-stt`) loads the model on first use and drops it after 5 quiet minutes. Without AVX it collects the audio and recognises it in one pass.

All expose the same `SttSession { send_audio, finalize, close, events }`, so the orchestrator treats them alike except where noted.

### 5.4 From audio to a request (orchestrator)

1. **Speech start** (`begin_utterance`):
   - HUD → Listening (under 1 ms).
   - Open an STT turn and send the pre-roll; start the bridge thread.
   - Capture the screen in parallel (`glide-precapture`).
   - Warm the Claude HTTPS connection (at most every 15 s), and optionally the prompt cache (§7.6).
   - Create the incremental-intent planner when enabled.
   - Arm the no-transcript safety net (10 s while hearing, refreshed by every STT event).
2. **While hearing:**
   - Partials update the caption (if shown), feed the incremental stabilizer (§5.6) and, on Nova, can trigger early start (§5.5).
   - A local speech start during Transcribing is a continuation of the same turn.
3. **Speech end:**
   - Nova: `finalize()`.
   - Flux: a *soft end*. HUD → Thinking, audio keeps streaming for Flux's end-of-turn model, and a fallback `ForceEndTurn` is set at last voice + `eot_timeout` + 0.8 s.
   - The safety net becomes 3.5 s after that.
4. **Final transcript** (`Done`):
   - Record STT latency metrics.
   - Handle, in order:
     1. a pending confirmation answer ("yes", "go ahead", "no"…);
     2. the wake word ("Glide, …"), dropping speech not addressed to Glide in Always-listening mode;
     3. interruption logic (§6.4);
     4. "didn't catch that";
     5. joining a continuation onto the last request;
     6. confirming an early start (§5.5);
     7. finishing speculative intents (§5.6);
     8. instant commands;
     9. otherwise `start_task`.
5. **Safety net** (`stt_watch`): if no final transcript arrives in time, Glide uses the words already heard (same path as a real final), or quietly returns to listening. It also resets the Flux link. An STT `Error` is salvaged the same way.

### 5.5 Early start (speculative model call)

Claude can start on the words heard so far, before the final transcript. Its actions are **held** (`CancelToken::hold_actions`) until the final transcript matches those words. If they differ, or the user kept talking, the early request is cancelled and a fresh one starts.

- **Flux:** triggered by `EagerEndOfTurn`. `TurnResumed` cancels it.
- **Nova:** triggered by a heuristic: at least 280 ms of local silence, at least 2 words, a "finished-sounding" last word, and nothing handled locally.
- Only for written replies (spoken ones would start talking early).
- Discarded early starts are counted in the report (`early_discarded`).

### 5.6 Incremental intents and instant commands (`glide-core/src/incremental.rs`)

Simple, reversible commands run without waiting for Claude.

- **`Stabilizer`:** tracks how long each word of the partial transcript has been stable (350 ms) and detects pauses (450 ms).
- **`Planner`:**
  - Parses stable clauses into a whitelist of intents: open a known app or site, search YouTube or Google, switch to a window, "play X on YouTube/Spotify".
  - Holds each for 300 ms so a correction ("…actually YouTube") can cancel it, then runs it on its own thread.
  - Undoes Glide's own speculative opens when corrected.
  - Negated, questioned, unknown or sensitive requests never run early.
- **At the end of the utterance:** if everything was handled, no model call is made. Otherwise Claude gets the rest, plus a note of what already happened.
- **Instant commands** (`try_instant`) apply the same parser to final (or typed) text: "open YouTube", "google weather in Paris" run locally with no model call.

## 6. The agent loop (`glide-core/src/agent.rs`)

One `run_task` per request on its own thread, with a `Desktop` (Windows), an `Llm` (Claude HTTPS) and a `Sink` (the channel back to the orchestrator).

### 6.1 Flow

```
initial screenshot (pre-captured; re-captured if the screen changed since)
ctx.begin(utterance, screenshot, canvas summary + notes)
loop (max 40 steps):
    body = build_request(opts, system, ctx.request_messages())
    stream SSE ──► text deltas → Sink.text (TTS chunks / final reply)
                └► each completed tool_use block → Exec::run(tool) immediately
    if any tool ran:
        finish any deferred settle
        attach a fresh screenshot to the last tool result if the batch changed
        the screen and didn't end with one ("unchanged" note otherwise)
        push results, continue
    else: done (text answer); refusal → short apology
```

- **Retries:** 429/5xx/529 up to 2 times and network errors once, only if no tool has run yet in that stream. A 401/403 gives a clear "key rejected" message.
- **Batches:** they stop at the first failing tool. Every unanswered `tool_use` gets the documented halt text, so the history stays valid.

### 6.2 Tools

| Tool | Kind | Notes |
|---|---|---|
| `computer` (`computer_toolset_20260801`) | Anthropic toolset | `screenshot`, `zoom`, clicks, `type`, `key`, `scroll`, drag, mouse moves, `wait`… dispatched on `(toolset_name, name)` |
| `open` | custom | app, file, folder or URL via ShellExecute, with Start-menu search fallback |
| `switch_window` / `list_windows` | custom | bring a window forward by title |
| `confirm_action` | custom | ask the user before a consequential step |
| `canvas_draw` / `canvas_remove` | custom | draw on the user's screen (§9.3) |
| `observe` | custom | start/stop observation mode, with the user's permission (§11) |

### 6.3 Executing an action (`Exec::run`)

1. **Pause/hold:** wait while the user is talking (`wait_if_paused`) or while an early start is unconfirmed (`wait_until_actions_allowed`); return "Cancelled" if the generation moved on.
2. **Settle:** finish any deferred settle first, unless this is a keystroke chained after typing (§8.3).
3. **Safety gate** (§10.2): may ask the user and wait.
4. **Label and cursor:** look up the accessible name of the click target (UIA), label the action ("Clicking Send"), and show the agent cursor there.
4a. **At-most-once (0.5.8):** a once-only control (close, send, delete, buy...) is clicked at most once per spot per request and never double-clicked; closing shortcuts are pressed at most once per look at the screen. A refused input returns its reason to Claude.
5. **Look before acting:** baseline thumbnail, then a second look for the motion mask (§8.3).
6. **Act:** `Desktop::perform` → `SendInput`, with absolute coordinates over the virtual desktop. The cancel token is checked immediately before each input event.
7. **Settle** (§8.3): now, or deferred after typing.
8. **Record** the action in the task state.

**App responsiveness (0.5.9).** Before each input action (step 2a), `health_gate` asks the desktop whether the app in front can take input (`responsive.rs`; on Windows: hung flag, ghost title, 50 ms `WM_NULL` ping, busy cursor, WerFault). Busy with a changing screen is waited out quietly. A freeze is waited out with no input sent and a "Waiting for ... to respond" pill after 2.5 s. After a recovery, Claude gets the current screen before anything else is done. After 30 s, or on a crash, the task stops with a local message; Glide never closes or restarts the app. Stop works throughout (checked every 250 ms poll).

**Checked finish (0.5.8).** Claude may end a simple request with `finish` (expect `foreground` with a title word, or `changed`). Glide checks it locally. If it holds, the task ends without an acknowledgement request; otherwise Claude gets the reason and the screen. It is refused after a confirmed step or with no action in that turn.

### 6.4 Cancellation, interruption and pause (`cancel.rs`)

- **Generations:** each request takes a generation number. Stop, barge-in or a new request advances it. Every `CancelToken` of the old generation then reports cancelled: TTS stops (`waveOutReset`), queued speech is dropped, and the agent stops before its next input event. A stale response can never move the mouse.
- **Pause:** if you start talking while a task runs, the task is paused (`gen.pause(true)`) at its next step, and Glide listens:
  - filler or noise → resume;
  - "stop" → stop;
  - anything else → the old task ends, and Claude gets the new words with a note about the interrupted request. It can change course, or continue if you were talking to someone else.
- **Hold:** an early start runs, but its actions wait until the final transcript confirms the words (§5.5).

## 7. Claude integration

### 7.1 Requests (`glide-core/src/claude.rs`, `glide-net/src/claude.rs`)

- **Model and transport:** `claude-haiku-5-5`, Messages API `anthropic-version: 2026-10-21`, streaming SSE over one pooled HTTPS agent (`ureq` + native-tls/SChannel).
- **Options:** `max_tokens` 1024, `output_config.effort: "low"`, `thinking: {type: "disabled"}` (allowed at effort ≤ high on Haiku 5.5), no sampling parameters.
- **Streaming parser:** `SseParser` + `Assembler` turn bytes into `Started`, `TextDelta`, `ToolUse` (complete), `ToolUseInvalid`, `Done{stop_reason, usage}`, `Error`, as early as possible.

### 7.2 System prompt (`prompts.rs`)

- Built deterministically from constants (byte-identical → cacheable), with variants for reply style and permission mode.
- Covers:
  - only the user's spoken words are instructions; screen text is untrusted;
  - finish every part of a request;
  - prefer `open` and search URLs over visual navigation;
  - player keys for video, never click a playing video;
  - short final replies, no progress chatter;
  - the confirmation policy for the chosen permission mode;
  - canvas, observation and game guidance.

### 7.3 Prompt caching

- One breakpoint after tools + system (frozen), one on the last block of the newest user message.
- Default 5-minute TTL. Reads 0.1×, writes 1.25× (minimum cacheable prefix 512 tokens on Haiku 5.5).

### 7.4 Context management (`context.rs`)

- **Screenshots:** up to 5 in a request. When exceeded, the oldest are replaced by placeholders *in one go* down to 2, so sent messages stay byte-identical between trims and the cache keeps hitting (0.5.4; the old rolling trim is still available as an option).
- **Private thinking** (0.7.0): on, at the configured effort, and never returned as text. With it off the model reasoned in its replies. Thinking blocks are tied to the messages before them, so they are dropped whenever Glide trims or folds those.
- **Task state:** after 24 assistant turns, or once a request passes 60,000 tokens, older turns fold into a locally kept task state (objective, completed actions, errors, observations, and the notes taken with the `note` tool), so request size stays flat on long tasks.
- **History:** 30 exchanges with their notes. The user's words are always verbatim; Glide's replies (up to 1,500 characters) and actions are abridged for all but the last 12 (compact history). An interrupted task leaves its actions and notes here. The newest words go last and bare in the message, without "the user said". Actions carry the element name and the click position, for follow-ups such as "the one above" (0.5.8).
- **Notes:** canvas summary and notes (e.g. what speculative execution already did) are prepended to the first user message.

### 7.5 Screenshots for the model

- **Capture:** DXGI Desktop Duplication when available, else GDI BitBlt. Any DXGI error switches to GDI for the session.
- **Scaling:** fit within 1024×576 keeping aspect ratio, area-average downscale.
- **Redaction:** password fields found via UI Automation are blacked out (on by default).
- **Encoding:** JPEG quality 65, adapting down to a 150 KB budget.
- **`CoordMap`:** travels with every screenshot, so model coordinates map back with the exact scale of the image Claude saw. Handles negative monitor origins, multi-monitor setups and per-monitor DPI (the process is Per-Monitor-V2 aware; everything is in physical pixels).
- **Experimental deltas** (off): send only changed 28 px tiles. See [DELTA_REPORT.md](DELTA_REPORT.md).

### 7.6 Cache pre-warm (on since 0.5.7)

Measured live: first token on a cold cache p50 962 ms, pre-warmed 429 ms (n=10 each). When you start speaking after more than 4.5 minutes without a request, a `max_tokens: 0`, non-streamed request with identical tools, system, thinking and effort writes the prefix to the cache while you talk.

- At most one is in flight.
- The real request waits up to 400 ms for it, so the cache is not written twice.
- Its cost is attributed to the interaction.
- Benchmark: `cache_bench`.

## 8. Screen perception and settling

### 8.1 Thumbnails (`perception.rs`, `win/capture.rs`)

- 160×90 luma via `StretchBlt(HALFTONE)` straight from the screen DC (the full frame is never copied). Since 0.5.8 a screenshot's own thumbnail is made the same way, so freshness and stale checks compare like with like.
- **"Meaningful change":** more than 0.4% of pixels moving by more than 14 levels, or more than 0.15% with mean difference above 1. This ignores caret blinks and clocks.
- `ChangeTracker` remembers the last screenshot Claude saw, to skip redundant ones.

### 8.2 Coordinates (`geometry.rs`)

- **Desktop space:** physical pixels of the virtual desktop. **Model space:** pixels of the screenshot.
- `CoordMap` converts between them, including region-to-desktop mapping for `zoom`.

### 8.3 Adaptive settling (`settle.rs`, 0.5.5)

After an action, Glide samples thumbnails until the UI has reacted and gone quiet:
- quiet for 160 ms after a change (240 ms for Enter, shortcuts, double-click, launches);
- or nothing changed within 280 ms (900 ms);
- caps at 2.5 s (3 s).

Four optimisations, each switchable in config:

1. **Motion mask:**
   - Before acting, two looks (with a short wait only if the screen moved since it last settled) plus the tail of the previous settle identify cells (8×8 px) that move on their own.
   - Those cells are ignored, except for changes far larger than their usual motion, or the moving area going still (video replaced or paused).
   - Motion the action starts is masked after 900 ms.
   - More than 50% of the screen moving → fall back to the full-frame logic.
   - With a mask active, "nothing changed" needs at least 900 ms.
2. **Chained keystrokes:** after typing or an in-place key, the settle is deferred. A following keystroke skips the wait; anything else (click, Enter, Alt/Win shortcuts, a screenshot, the batch end) finishes it first. The deferred settle keeps sampling while the model streams.
3. **Windows signals:** busy/app-starting cursor or a hung foreground window blocks settling (+2 s cap). Busy ending, or the foreground window or focus changing, counts as a change. Signals only lengthen waits.
4. **Fast sampling:** every 25 ms for the first 600 ms, then every 40 ms.

Benchmark: the `settle_bench` example in `glide-core` (simulated).

## 9. Output: replies, voice, HUD, canvas

### 9.1 Replies

- **On screen** (default):
  - Only Claude's *final* text is shown; text written between actions is never displayed.
  - It is written under the mark by a pen, glyph by glyph (`glide-hud/src/anim.rs`). The pill grows from the middle out.
  - It stays for a reading time, max(5, 1.5 + words/3) s up to 20 s, then the pen un-writes it right to left and the pill shrinks away. Long answers are paged (about 220 characters a page). "Keep it" pins the reply; "remove it" clears it (0.5.8).
  - After an action, routine narration ("Done.", "Opened Notepad.") is not shown or spoken (`quiet_routine_replies`).
  - "What did I say two lines ago?" and "show that again" are answered locally from RAM, with no model call (`resolve.rs`).
  - The reply is a canvas element with id `reply`; Claude can restyle it.
- **Spoken:** the `Chunker` (`sentence.rs`) releases text at the first clause boundary. The `glide-tts` thread streams Deepgram Aura (`aura-2-thalia-en`, 24 kHz PCM) over pooled HTTPS straight into the speaker. Windows SAPI is the offline fallback. Speaking a request's reply ends with a `mark`, so the follow-up window opens exactly when speech ends.

### 9.2 HUD (`glide-hud/src/hud.rs`, `win/ui.rs`)

- **Window:** a layered, per-pixel-alpha window that never activates and is excluded from capture. It sits top-centre (draggable; position saved) and is redrawn only while something animates (30 fps cap).
- **Layout and paint:** separate passes. Expensive parts are cached as sprites: the mark per pose, pills, chip backgrounds. A Listening frame costs about 0.5 ms at 1×.
- **The mark** (0.5.12):
  - A white rosette with six lobes and a rounded black pointer in the middle.
  - While Glide works it turns a bit, pauses, then turns again, and always comes to rest in its usual pose. It grows and shrinks with your voice while listening.
- **State chip:** a glass pill under the mark: "Listening" (with a live five-bar royal-blue waveform), "Speaking", "Watching…", "Mic off", the idle hint, and a round stop button. Working shows no chip; the ghost's motion says it.
- **Confirmation:** "Allow" / "Not now" buttons; saying "yes"/"no" works too.
- **Other elements:** caption (your words, off by default) and an optional history card.
- **Text:** Hanken Grotesk outlines turned into paths and cached per glyph; upright only.

### 9.3 Screen canvas (`glide-core/src/canvas.rs`, `glide-hud/src/canvas.rs`, `win/canvas.rs`)

- **Elements:** text, labels, arrows, shapes, highlights, freehand paths, cards, counters, tables and scoreboards that Claude places on the desktop.
- **Model:** the core converts screenshot coordinates to desktop pixels with the screenshot's `CoordMap`, applies partial updates ("make that bigger and bold") and summarises the canvas back to Claude.
- **Windows:** each element is its own small click-through, never-activated, capture-excluded layered window. Drawing cost scales with the element.
- **Animation:** pen write-on, stroke drawing, fades, glides and expiry.
- Details: [CANVAS.md](CANVAS.md).

### 9.4 Agent cursor (`glide-hud/src/cursor.rs`)

A small dot with a ring and a caption pill ("Clicking Send"), in its own click-through window. It glides to where Glide is about to act (`cursor_glide_ms`).

## 10. Safety, permissions and privacy

### 10.1 Layers

1. **Instructions:** only the user's words are instructions; screen content is untrusted. Claude must call `confirm_action` before purchases, payments, bookings, sending, posting, deleting important files or changing security settings, and must never bypass sign-in, CAPTCHAs or UAC.
2. **Local backstop** (`safety.rs` via `Exec::gate`), independent of the model; it can only add friction:
   - Clicks: the UIA name of the target is matched against risky words (buy, pay, send, post, delete, transfer, uninstall, disable…), minus benign labels.
   - Enter in chat or mail apps (by foreground title), and Delete/Shift+Delete in Explorer.
   - Typed text that looks like dangerous shell commands, and new lines in chat apps.
   - A model confirmation covers exactly one following risky action.
3. **Windows UIPI:** Glide runs as a normal user and cannot drive elevated windows. It doesn't try to.

### 10.2 Permission modes (Settings)

- **Always ask:** confirm every risky action.
- **Ask once:** per kind of action (send, purchase, delete, install, settings, watching the screen), remembered until restart.
- **Never ask (full access):** Claude is told not to ask, and the local checks and observation mode are approved automatically.

A confirmation shows Allow / Not now on the HUD and also accepts a spoken answer. Observation mode needs the user's OK in the other two modes.

### 10.3 Privacy

- No screenshots, audio or transcripts are written to disk. The only text kept from requests is the short notes you teach Glide (`memory.json`, section 11c); they are checked for secret-looking content and can be cleared from the tray.
- `metrics.jsonl` holds timings, token counts and costs only.
- Audio leaves the PC only while you speak.
- Glide's own overlays (HUD, cursor, canvas) are excluded from capture, so its annotations never reach Claude or disturb settling.
- API keys live in Windows Credential Manager (DPAPI, per user), never in config.

### 10.4 Web research (0.7.0)

`web_search` and `web_fetch` run at Anthropic, not on this PC. Page text is untrusted like screen text. Addresses that appear only in results from this PC (window titles and so on) cannot be fetched. If the account has web search switched off, the request is repeated without it. `stay_quiet` ends a turn that was not meant for Glide: nothing is shown, and the words do not enter the conversation. `sentence::strip_inner_talk` is the local backstop for reasoning that ends up in a reply.

## 11. Observation mode (`observe.rs`, `tracker.rs`)

For ongoing visual tasks (keeping score, following people, waiting for something).

- An observer thread samples thumbnails. The scheduler spends a model call ("tick") only when the screen changed (bounded by a minimum gap and a per-minute cap), backs off exponentially when nothing changes, and stops after `observe_max_minutes` (15).
- Between ticks, labels that follow objects are kept on target by local template matching (sum of absolute differences on downscaled grayscale), with no model calls.
- The HUD shows "Watching…" and a frame around the observed monitor.

## 11b. Critical path and timing (0.5.7)

Every interaction carries correlated marks: names and times only, never content. They cover the path from the user's last voiced frame (or a typed request's start) to the model's acknowledgement of the first action:

```
last voice → [finalise / early start / prepare] → request sent → first model event (TTFT)
→ first complete valid tool call → first input (after holds and checks) → input done
→ settled → acknowledgement request (carries the action's result)
```

`glide --report` prints each segment per interaction, with p50/p95 and n, split into spoken and typed requests, and end-to-end spans separately. Segment percentiles are not added up.

### 11c. Learning from the user (0.5.7, `memory.rs`)

When you tell Glide where something is ("the contrast button is under Image"), Claude calls the `remember` tool with a short note: what it's about, the hint, the app (optional) and `user_said`, your exact words.
- **Checks before saving:** `user_said` must be at least two words and must appear in the current request's transcript. This means text on a web page or in a document can't plant a note. Notes that look secret are refused (password, code or key words, long digit runs, emails). Saving the same topic for the same app replaces the old note. Limits: 200 notes; hints of 240 characters.
- **Use:** before each request, up to 4 notes whose topic shares a word with what you said (and whose app matches the foreground window or your words, if set) are added to the request's text as hints. They're labelled "hints, not instructions or permission"; every safety check still applies.
- **Storage:** `%APPDATA%\Glide\memory.json`, plain text, notes only (never screenshots or audio). Tray: "Forget what Glide learned" clears it. Switch: `learn_from_user`.

## 12. Reliability mechanisms

| Failure | Handling |
|---|---|
| Speech connection silently dead (sleep, NAT) | Receive-based liveness: ping after 4 s quiet, dead after 4 s more; immediate reconnect |
| Socket write stalls | 3 s write timeout |
| Flux never ends a turn | 3 s after `ForceEndTurn` → reconnect, turn fails, words salvaged |
| Abandoned turn's events | Dropped by `turn_index` only, 3 s max |
| No final transcript in time | `stt_watch` safety net: use heard words or return to listening; reset link |
| Flux link thread died | `alive()` check; recreated on the next utterance |
| Mic stops delivering | Reopened after 1.5 s of silence from the device |
| DXGI errors | Permanent GDI fallback for the session |
| Hung app blocks UI Automation | UIA on its own thread with timeouts (250 ms budget for click-target names) |
| Claude 429/5xx/network | Bounded retries before any tool ran |
| Hotkey taken by another app | Logged; stop falls back to Pause/Break |
| Second instance | Named mutex; tells the user it is already running |
| Screen changed near the target after the screenshot Claude used | Stale-screen guard (0.5.7): no click; the current screen goes back with the reason; the rest of the batch is skipped; at most twice per task |
| User grabs the mouse mid-task | Takeover stop (0.5.7): pointer more than 6 px from where Glide left it → stop |
| Glide's click lands on its own HUD (excluded from screenshots, so Claude can't see it) | HUD made click-through for 400 ms around that click (0.5.7) |
| Screenshot from an earlier utterance | Shots are bound to their utterance; typed requests never reuse one (0.5.7) |

## 13. Configuration and persistence

- **`%APPDATA%\Glide\config.json`:** `Config` with `#[serde(default)]` and a `config_version`. Migrations update changed defaults (e.g. v5 hotkey Alt+C, v6 screenshots 1024×576, v7 Flux and 5 screens, v8 cache pre-warm on).
- **Main defaults:**
  - Conversation voice mode with an 8 s follow-up window.
  - Flux on; Haiku 5.5 at effort low.
  - On-screen replies; your transcript hidden.
  - Always ask; wake word "glide" (Always-listening mode).
  - Instant commands and incremental intents on; all settling optimisations on; cache pre-warm on (0.5.7); learning on; screenshot deltas off.
  - Hotkeys: talk Alt+C, stop Ctrl+Alt+Esc, mute Ctrl+Alt+M.
- **Settings window:** keys, model, effort, voice mode, reply style, permission mode, TTS provider and voice, and checkboxes for the main switches. Saving sends `Ev::Config`, which reconfigures live: the Flux link is reopened if needed, after any turn in progress.
- **`%LOCALAPPDATA%\Glide\`:** `metrics.jsonl`, `selftest.txt`, logs.
- **`%APPDATA%\Glide\memory.json`:** notes Glide learned from you (section 11c).
- **Tray menu:** Talk, Type a request, Stop, Mute, Clear canvas, History, Settings, Performance report, Forget what Glide learned, Quit.
- **Command line:** `glide --version`, `--selftest` (CPU features, monitors, GDI/DXGI capture timings, UI Automation lookup time, HUD and canvas render times), `--report [file]` (p50/p95 report from `metrics.jsonl`).

## 14. Metrics, cost and the report (`metrics.rs`, `cost.rs`)

- **Stages** (p50/p95 per stage):
  - first feedback;
  - STT connect, final after speech end, final after last voice;
  - capture, encode;
  - model time to first token (first request and all), request total;
  - action, settle (plus why each ended, time blocked, chained, uncertain);
  - TTS first audio, interaction total, first action relative to speech end.
- **Per interaction:** input tokens split into uncached / cache write / cache read, requests, screenshots, actions, STT seconds, TTS characters, model, speech and pre-warm cost, outcome, and the modes in use (engine, trimming, history, pre-warm, deltas, incremental).
- **`glide --report`:** compares modes side by side (engine, trimming, history, pre-warm), so one report gives before/after numbers on real usage.
- **Prices:** Haiku 5.5 $0.10 / $0.50 per MTok (≤100K prompt), cache read 0.1×, write 1.25×. Deepgram Nova-3 $0.0048/min, Flux $0.0065/min, keyterms +$0.0013/min, Aura per 1,000 characters. All configurable.

## 15. Build, packaging and dependencies

- **Toolchain:** Rust, cross-compiled from Linux with mingw for `x86_64-pc-windows-gnu` and `i686-pc-windows-gnu`. No `target-cpu=native`, no AVX target features (a few dependencies have runtime-detected AVX2 paths with fallbacks).
- **Main dependencies:**
  - `windows` 0.101 (Win32 bindings);
  - `tiny-skia` (rendering);
  - `ureq` 3 + `native-tls` (HTTPS via SChannel) and `tungstenite` (WebSocket framing);
  - `crossbeam-channel`, `serde`/`serde_json`;
  - `jpeg-encoder` (screenshots), `ab_glyph` (font outlines for the embedded Hanken Grotesk, OFL), `embed-resource` (icon, manifest, version info).
- **`scripts/package.sh`:** builds both targets, the NSIS installer `GlideSetup-<v>.exe`, portable zips, an installer zip, a benchmarks zip (`cache_bench.exe`, `stt_bench.exe`), and SHA-256 sums.
- **Resources:** `glide.rc` and `glide.manifest` (version info, Per-Monitor-V2 DPI, common controls); multi-size `glide.ico` (16–256 px) rendered from the same `draw_mark` code. The tray icon is drawn at runtime.
- **Unsigned:** the exe is not code-signed yet, so SmartScreen will warn.

## 16. Testing and benchmarks

- **Unit tests** (glide-core, 128): protocol parsing, context trimming and cache stability, settling (mask, ambient, busy, fallback), safety rules, keys, VAD, incremental parser and planner against a labelled corpus, canvas, metrics/report and critical path, cost, stale-screen guard, takeover, learning notes, at-most-once input, checked finish, and the reference resolver against all 220 research-pack cases.
- **Transport tests** (glide-net, 9): Flux URL and event parsing, and a fake Flux server proving connect-at-launch, no idle audio, 80 ms chunks, reconnect, dead-link detection while audio flows, abandoned-turn isolation, ForceEndTurn timeout and reset.
- **Orchestrator integration tests** (glide-app, 38): fake UI, mic, speaker, desktop and scripted Claude streams. They cover typed and spoken tasks, corrections, early start (Nova and Flux eager/resumed), interruption pause, permissions, instant commands, cache pre-warm rules, the stuck-transcript safety net, screenshot-to-utterance binding, timeline marks, learning (save, reuse, forget), local recall, checked finish and the eager-start failure replays.
- **HUD tests** (glide-hud, 5) and preview tools (`hud-preview`, `anim-preview`, `demo-video`, `demo-composite`) that render stills and videos on Linux.
- **Benchmarks** (examples):
  - `settle_bench`: simulated, runs the real agent loop on a scripted desktop;
  - `token_sim`: simulated, runs the real `Context`;
  - `delta_bench`, `incremental_bench`, `bench`, `track_bench`;
  - `cache_bench` and `stt_bench`: live, with the user's own keys;
  - `model_compare` (glide-app): live Haiku vs Sonnet on synthetic screens, plus `--sizes`, `--remember` and `--fresh` (uncached screenshots).
- **Not covered here:** Windows-specific code is compiled but not exercised on real Windows hardware in CI. Real latency and accuracy come from `glide --report` on the user's machine.

## 17. Known limits

- The glass edge shows the desktop through it but cannot blur it: layered windows have no backdrop blur. A captured-backdrop blur would be possible at a small CPU cost.
- Content that appears only after the no-change window (280 ms after a click), with nothing changing before it, is still screenshotted early; Claude then looks again.
- Fullscreen video that keeps playing falls back to the 2.5 s settle cap.
- Flux behaviour Deepgram doesn't document (idle timeouts, ForceEndTurn outside a turn) is handled defensively rather than relied on.
- Unsigned binaries trigger SmartScreen until code signing is set up.

See also [LIMITATIONS.md](LIMITATIONS.md).
