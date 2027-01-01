# Benchmarks

Nothing here is a target-hardware result. Numbers are labelled with the machine they came from.

## Portable pipeline stages (cloud dev VM)

Machine: 4-vCPU Intel Xeon @ 2.10 GHz (cloud VM), Linux, release build. Command: `cargo run --release -p glide-core --example bench`. Synthetic busy desktop image (text strokes plus a gradient region), so JPEG sizes are pessimistic.

| Stage | p50 ms | p95 ms |
|---|---|---|
| Downscale 1366x768 -> 1280x720 | 9.1 | 12.6 |
| JPEG encode 1280x720 | 9.7 | 10.4 |
| Downscale 1920x1080 -> 1280x720 | 9.5 | 10.1 |
| JPEG encode 1280x720 (from 1080p) | 19.9 | 22.3 |
| 160x90 luma thumbnail (software, from frame) | 0.5-0.7 | 0.6-0.9 |
| Thumbnail diff | 0.01 | 0.01 |
| Energy VAD per 20 ms frame | < 0.001 | < 0.001 |
| Build + serialize a 10-turn request with 3 screenshots | 0.45 | 0.48 |

A 1280x720 screenshot costs 1,196 visual tokens (`ceil(w/28) * ceil(h/28)`).

HUD rendering (`cargo run --release -p glide-hud --features preview --bin hud-preview`): 0.35 ms per animated listening frame at 1x scale, after warm-up.

Expect a Core 2 / Core Duo class CPU to be roughly 3-6x slower per core than this VM for these integer-heavy loops; that estimate is not a measurement.

## Network plumbing (cloud dev VM, invalid key on purpose)

`cargo run -p glide-net --example netcheck`: Claude Messages request answered with HTTP 401 in 95 ms on a fresh connection and 33 ms on the pooled connection; Deepgram WebSocket rejected with 401 after 424 ms through an HTTP CONNECT proxy. This shows connection pooling working, not model latency.

## Estimated tokens and cost per interaction (arithmetic, not measured)

Claude Haiku 5.5 at $0.10 / $0.50 per million input / output tokens; cache reads 0.1x, cache writes 1.25x.

A one-step request ("open Notepad"): first request carries the cached tools + system prefix, about 100 tokens of text and one screenshot (~1,200 tokens); the follow-up request after the action carries up to two screenshots plus the action. Roughly 4,000 input tokens and 60 output tokens in total, under $0.001 for Claude. Speech adds the Deepgram rates configured in `pricing`.

## Screenshot deltas (simulated)

See [DELTA_REPORT.md](DELTA_REPORT.md): -33% (masked) and -37% (crop) average request upload across six synthetic scenarios, -50% to -63% for small changes, no change for scrolling and window switches (automatic fallback). Not adopted as default because model reliability is unmeasured.

## Incremental intents (simulated)

See [INCREMENTAL_REPORT.md](INCREMENTAL_REPORT.md): median first correct action +0.69 s after the end of speech vs +1.95 s, median completion 1.29 s vs 3.75 s, model requests -55%, 45/45 corpus utterances correct, 0 unsafe speculations, 7 undone actions (late corrections). Timings are assumptions; decisions come from the real engine.

## Screen canvas (cloud dev VM)

Parse + render of 11 mixed elements 9.1 ms; scoreboard re-render 1.5 ms; local tracking 0.02-0.07 ms per label per step (matching only). See [CANVAS.md](CANVAS.md#performance).

## How to get real numbers

1. On the target PC, run `glide.exe --selftest` (no network). It reports GDI and DXGI capture, thumbnailing, encoding, VAD, HUD frame time, UI Automation latency, CPU features and memory.
2. Use Glide normally for a few days with the performance log on, then open tray menu, then "Performance report". It lists p50/p95 for every stage (VAD, STT connect, STT final, capture, encode, model TTFT, model request, action, settlement, speech-end to first audio, barge-in to silence), session CPU and peak memory, and token use and estimated cost per interaction.
3. `glide.exe --report` prints the same summary from `%LOCALAPPDATA%\Glide\metrics.jsonl`.
