# Screen canvas and observation mode

Glide can put things directly on your screen (text, labels, arrows, shapes, highlights, freehand paths, cards, counters, tables, scoreboards) and, with your permission, keep watching the screen for ongoing activities such as keeping score or keeping name labels on people in a video call.

![Canvas elements rendered by Glide's renderer: text, an arrow and explanation card on a diagram, a highlight and circle, name labels above two people, a scoreboard, a counter, a table and a freehand path](images/canvas-scene.png)

*Rendered by the real renderer through the same parsing path as Claude's tool calls, over a synthetic backdrop.*

## What you can ask

| You say | What Glide does |
|---|---|
| "Can you hear me?" (and asks to see it) | Draws "Yes, I can!" on the desktop |
| "Explain this diagram" | Arrows and short cards pointing at the parts |
| "Make that text bigger and bold" | Updates the existing element (by id); nothing is redrawn from scratch |
| "Label these two people Ryan and Ali" | Labels above each person, using the names you gave; they follow the people while observation is on |
| "We're playing rock-paper-scissors, keep score" | Asks permission to watch, draws a scoreboard, updates it after each round, asks when a round is unclear |
| "Clear the screen" | Removes everything (also in the tray menu: "Clear screen drawings") |

## Tools Claude has

- `canvas_draw`: create an element, or update one by id with only the fields that change. Kinds: text, label, arrow, line, rect, circle, highlight, path, card, counter, table, scoreboard. Style: font size, weight (regular, medium, semibold, bold), colour, background (none, dark, light, colour), opacity, alignment, stroke width. Anchors: screen, a window (follows it when it moves, hides when minimised), or an object box (follows it while observing). Optional auto-remove after N seconds. Coordinates and sizes are screenshot pixels; Glide converts them with the exact scale of the screenshot Claude was looking at.
- `canvas_remove`: one element by id, or everything.
- `observe`: start or stop observation mode, with a short purpose and a suggested interval.

At the start of every request Claude gets a one-line-per-element list of what is on the canvas, because its own drawings are hidden from its screenshots.

## How the overlay works (Windows)

- Every element is its own small layered window: click-through (`WS_EX_TRANSPARENT`, `HTTRANSPARENT`), topmost, never activated (`WS_EX_NOACTIVATE`), so it never steals focus or blocks clicks.
- Every overlay window is excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`), so Glide's drawings never reach Claude or confuse change detection. On Windows builds older than 10 version 2004, where exclusion is unsupported, Glide hides the canvas for the instant of each screenshot instead.
- Positions are physical desktop pixels in a per-monitor-DPI-aware process, so elements land correctly on any monitor and any scaling.
- Drawing cost scales with the element, not the desktop: an element is rendered once with tiny-skia and re-rendered only when it changes. Fade-in and label movement are window moves, not redraws.
- Window-anchored elements follow their window through an `EVENT_OBJECT_LOCATIONCHANGE` hook, which is installed only while such elements exist. Nothing polls.

## Observation mode

- **Only with permission.** When Claude calls `observe start`, Glide asks "I'll keep watching your screen for {purpose} until you say stop. OK?" and starts only after you say yes or click Allow. This check is in Glide's code, not only in the prompt.
- **Obvious indicator.** While observing, the HUD chip shows an eye icon and "Watching · {purpose}" with the stop button, and a thin bright frame surrounds the observed monitor.

  ![Watching chip](images/watching-chip.png)
- **Immediate cancellation.** The stop button, `Ctrl+Alt+Esc`, or saying "stop" ends observation at once; ticks that arrive afterwards are ignored.
- **Adaptive and change-driven.** A 160x90 thumbnail is sampled locally on an adaptive schedule. A model call ("observation update") happens only when the screen changed meaningfully; with no change the interval backs off up to about 15 s, with one "still watching" update after 30 s of no change. Updates are capped at 30 per minute, never overlap a running request, never interrupt you while you speak, and observation stops by itself after 15 minutes (configurable as `observe_max_minutes`).
- **Local tracking between updates.** Labels anchored to objects (for example people in a camera feed) follow their object with grayscale template matching on a small region around it, about 8 times per second, with no model calls. If tracking loses an object, the next update asks Claude to re-anchor or remove that label.
- **Camera.** Glide never opens the camera itself. It can only see a camera feed that is visible on screen (for example in the Camera app or a video call), and only while observation is on or during a request.
- **Identities.** Claude is told to label people only with names you provide and never to guess who someone is.
- Silent updates stay out of the conversation summary; only updates where Glide said something are remembered.

## Performance

Measured on the 4-vCPU cloud dev VM (not the target PC):

| Item | Result |
|---|---|
| Parse + render 11 mixed elements | 9.1 ms total |
| Re-render a scoreboard after a score change | 1.5 ms |
| Tracking step, person-sized object | 0.07 ms (matching only; the screen-region capture is extra and is in the self-test) |
| Tracking step, small object | 0.02 ms |
| HUD frame with the watching chip | ~0.4 ms |

`glide.exe --selftest` measures region capture for tracking and canvas element rendering on your PC.

While observing, the CPU cost is a thumbnail every 0.8-15 s plus, if labels are tracked, small region captures about 8 times per second. With no observation and a static canvas, the canvas costs nothing: the windows are composited by Windows and Glide does no work.

## Limitations

- Not yet run on real Windows hardware; the overlay code compiles for Windows and its logic is unit tested, but behaviour on a real desktop (fades, hooks, multi-monitor placement) has not been seen yet.
- No live Claude calls were made: how well Claude Haiku 5.5 places annotations, judges rock-paper-scissors hands or keeps scores is unmeasured. Claude is told to ask when a result is ambiguous.
- Local tracking is template matching: it handles moderate movement and gradual appearance changes, not occlusion, fast motion, people swapping places or leaving and coming back. Claude re-anchors on the next update when tracking is lost.
- An element anchored to an object outside the monitor being observed is not tracked.
- Fonts: Hanken Grotesk only (Regular, Medium, SemiBold, Bold); no italics.
- Up to 48 elements, 600 characters of text per element, 14 table rows, 12 scoreboard entries, 400 path points.
