# Screenshot delta pipeline: comparison report

**Outcome: not adopted as the default.** Full screenshots stay the default (`"screenshot_delta": "off"`). The delta pipeline ships as an opt-in experiment (`"masked"` or `"crop"` in `%APPDATA%\Glide\config.json`, or the Settings checkbox for masked mode), so it can be measured on real hardware with the real model before any decision to adopt it.

Why: in simulation it clearly reduces upload size and (crop mode) image tokens, but the adoption bar was "meaningful improvement **without compromising reliability**", and reliability (does Claude act as accurately when it sees partial images) has not been measured with the real API. That can only be measured with real requests, which were not possible in the development environment (no API keys).

## What was built

`crates/glide-core/src/delta.rs`, wired into the agent loop (`agent.rs`), off by default.

- After an action, the new screen (at model resolution) is compared with the last full screenshot (the **keyframe**) on a 28 px tile grid, the same grid Claude's image tokens use. A tile counts as changed if more than 1% of its pixels changed by more than 24 levels; changed tiles are grown by one tile of context.
- **Masked mode**: a full-size image where unchanged tiles are flat gray. Coordinates are identical to a full screenshot; image tokens are unchanged; JPEG bytes drop because flat areas compress to almost nothing.
- **Crop mode**: only the bounding box of the changed tiles, with its offset stated in text. Fewer bytes and fewer image tokens, but Claude has to add the offset when clicking inside the crop.
- Every full screenshot is labelled "Screenshot #N"; every partial one says which keyframe it refers to and where it sits.
- **Automatic fallback to a full screenshot** when: there is no keyframe; the model asked for a screenshot itself; the monitor, resolution or scale changed; more than 30% of tiles changed (scrolling, window switches, large video); or the keyframe would fall out of the 3-screenshot context (at most 2 partial images or zooms per keyframe, so the keyframe is always still in the request).
- The first screenshot of every request is always full.

Tests: 4 unit tests for the encoder (deltas, tile-aligned regions, every fallback, off mode) and an agent-loop test checking that partial screenshots are sent, labelled, and that every request still contains the keyframe it refers to.

## Simulated benchmark

**Simulated.** Synthetic 1280x720 screens (browser-like page with text, sidebar, photo), 7-8 steps per scenario, run through the same 3-screenshot rolling context as the agent. No network, no model. Machine: 4-vCPU Intel Xeon 2.1 GHz cloud VM. Upload time = request bytes / uplink speed (no TLS/RTT overhead). Command: `cargo run --release -p glide-core --example delta_bench`.

The synthetic screens are busier than typical UI, so absolute JPEG sizes (~170 KB per full screenshot) are pessimistic; the relative differences are the useful part.

| Scenario | Mode | Full / partial images | Avg request upload | Image tokens per request | Encode ms (p50) | Upload @ 1 / 5 / 20 Mbps | Changed pixels not sent |
|---|---|---|---|---|---|---|---|
| Typing in a field | full | 8 / 0 | 504 KB | 3,417 | 21.1 | 4.13 / 0.83 / 0.21 s | 0% |
| | masked | 3 / 4 | 219 KB (-57%) | 3,075 | 17.9 | 1.79 / 0.36 / 0.09 s | 0% |
| | crop | 3 / 4 | 189 KB (-63%) | 1,221 (-64%) | 5.5 | 1.55 / 0.31 / 0.08 s | 0% |
| Hover tooltip | full | 8 / 0 | 510 KB | 3,417 | 18.2 | 4.18 / 0.84 / 0.21 s | 0% |
| | masked | 3 / 5 | 229 KB (-55%) | 3,417 | 19.1 | 1.88 / 0.38 / 0.09 s | 0% |
| | crop | 3 / 5 | 193 KB (-62%) | 1,295 (-62%) | 8.4 | 1.58 / 0.32 / 0.08 s | 0% |
| Scrolling | full | 8 / 0 | 477 KB | 3,417 | 11.2 | 3.91 / 0.78 / 0.20 s | 0% |
| | masked | 7 / 1 | 474 KB (-1%) | 3,417 | 17.7 | 3.88 / 0.78 / 0.19 s | 0% |
| | crop | 7 / 1 | 472 KB (-1%) | 3,306 | 16.7 | 3.87 / 0.77 / 0.19 s | 0% |
| Window switching | all modes | 8 / 0 | 515 KB | 3,417 | 18-22 | 4.22 / 0.84 / 0.21 s | 0% |
| Video (640x360 player) | full | 8 / 0 | 469 KB | 3,417 | 9.9 | 3.85 / 0.77 / 0.19 s | 0% |
| | masked | 3 / 5 | 310 KB (-34%) | 3,417 | 15.5 | 2.54 / 0.51 / 0.13 s | 0% |
| | crop | 3 / 5 | 287 KB (-39%) | 1,920 (-44%) | 11.5 | 2.35 / 0.47 / 0.12 s | 0% |
| Multi-step (menu, dialog, typing, toast) | full | 7 / 0 | 489 KB | 3,389 | 11.5 | 4.01 / 0.80 / 0.20 s | 0% |
| | masked | 3 / 4 | 242 KB (-51%) | 3,389 | 15.5 | 1.98 / 0.40 / 0.10 s | 0% |
| | crop | 3 / 4 | 210 KB (-57%) | 1,414 (-58%) | 6.9 | 1.72 / 0.34 / 0.09 s | 0% |

Averages per request across the six scenarios:

| Mode | Upload | Image tokens | Image cost (Haiku 5.5, before caching) | Upload @ 1 Mbps |
|---|---|---|---|---|
| full | 494 KB | 3,412 | $0.00034 | 4.05 s |
| masked | 331 KB (-33%) | 3,355 (-2%) | $0.00034 | 2.71 s |
| crop | 311 KB (-37%) | 2,096 (-39%) | $0.00021 | 2.55 s |

Other measurements:

- **Fidelity**: in every scenario, 0% of changed pixels (difference > 8 levels from the keyframe) fell outside the region that was sent.
- **CPU**: tile comparison plus partial encoding costs about the same as encoding a full screenshot (masked) or less (crop, smaller image). Delta mode adds no measurable cost to the full-screenshot path when it falls back.
- **Memory**: one keyframe at model resolution (2.6 MB) plus a same-sized work buffer while encoding, about +5 MB peak.
- **Cost**: image tokens are cheap on Haiku 5.5 (~$0.0001 per full screenshot), so cost is not the motivation. The motivation is upload time on slow home connections, where it dominates latency.

## Interpretation

- Deltas pay off for the common case of agent work: small, local changes after clicks and typing (-50% to -63% upload).
- Scrolling and window switches change most of the screen; the pipeline falls back to full screenshots there, so they gain nothing and lose nothing.
- Video in part of the screen benefits moderately; a full-screen video would fall back.
- Masked mode keeps coordinates exactly as they are, so it does not change how Claude clicks; its risk is that Claude may misread the gray areas, although the note says what they are and the keyframe is always in context.
- Crop mode saves the most, but Claude must translate coordinates for clicks inside the crop. That is the main reliability risk and it is unmeasured.

## Not measured (and why)

| Item | Status |
|---|---|
| Task accuracy with the real model | Not measured: no API key in the development environment. |
| End-to-end latency with the real API (TTFT, network RTT) | Not measured. Only upload time was simulated. |
| Real screenshots on Windows | Not measured: no Windows machine available. |
| CPU/RAM on the target Core Duo-class PC | Not measured. |

## How to decide on real hardware

1. Use Glide normally for a day with the default (full screenshots).
2. Turn on "Experimental: send only changed screen areas" in Settings (masked mode) and use it for a day on similar tasks. For crop mode, set `"screenshot_delta": "crop"` in config.json.
3. Tray menu, then "Performance report". The **screenshot mode comparison** section shows, per mode, upload KB (p50/p95), interaction time (p50/p95) and how many requests completed.
4. Adopt a mode only if interaction time drops noticeably and tasks still complete (and feel) as reliably as with full screenshots. Otherwise keep `off`.
