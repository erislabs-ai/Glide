# On-screen replies, pen animation and the wake word (0.4.0)

## What changed

By default Glide no longer speaks. Its replies are **written on screen** in a
small dark pill under the mark, behind a pen. Everything Glide draws on the canvas (labels, text, arrows, shapes) is
written or drawn the same way.

![Reply written under the mark](images/pen-reply.gif)

![Labels, score update and doodle written with the pen](images/pen-canvas.gif)

Settings, **Replies**: *Written on screen* (default), *Spoken* (the old
behaviour) or *Written and spoken*.

## How the motion is built

The timings live in `glide_hud::anim::timing`.

| Moment | What happens | Timing |
|---|---|---|
| Pen appears | a ring (dark outline, light centre) pops in with a slight overshoot at the start of the ink | 160 ms, writing starts at 100 ms |
| Writing | glyphs appear one by one; the newest glyph fades in; the reply pill grows out from the middle of the mark to both sides, hugging the ring | 55 characters/s, never longer than 0.9 s |
| Finish | the ring slides out about a glyph's width and becomes a solid dot beside the ink | 50 ms hold, 180 ms slide |
| Rest | the dot rests, then shrinks away; **the reply keeps its dot** while it is shown | 900 ms rest, 130 ms shrink |
| Edit text | only the changed part is rewritten ("Luke 0" becomes "Luke 1": the pen comes back to the digit) | |
| Restyle ("make it red") | the text is rewritten from the start in the new ink, the pen centre shows the ink colour | |
| Shapes | arrows, lines, circles, rectangles and paths are drawn along their stroke with the pen at the tip; arrow heads fade in at the end; highlights wipe left to right | 1500 px/s, 250 to 900 ms |
| Panels | cards, counters, tables and scoreboards fade and lift in; changes crossfade | 220 ms in, 180 ms crossfade |
| Moves | tracked labels and moved elements glide | 180 ms |
| Removal | fades out | 160 ms |
| HUD chip | label changes crossfade with a small vertical slide while the pill eases to the new width ("Listening" becomes "Working") | 220 ms |

**Ink that reads on any background.** Labels and text default to bare ink
with no background. When Glide places one, it samples the brightness of the
screen behind it (a 16x4 GDI sample, Glide's own windows excluded), then uses
dark ink with a soft light halo on light content and white ink with a dark
halo on dark content. A colour that Claude asks for is kept as given.

**Layout.** The reply hangs in the slot under the chip. While your words are
shown there, the reply glides down below them, and it glides back up when
they clear. It is centred under the mark and grows to both sides as it is written. Only Claude's final words are shown; text between actions is dropped.

**Editable like any element.** The reply is the canvas element `reply`, so
"make it red" or "make it bigger" edits it, and Claude is told not to write a
new reply when it does. Text written after an action replaces the reply
before it ("Opening Notepad." becomes "Notepad is open."). A reply from an
earlier request disappears when new work starts. Replies fade out after
about 6 to 10 seconds.

**Cost.** One shared engine (`glide_hud::anim::Animator`) drives the Windows
overlay and the preview tool. While something is writing, the HUD timer runs
at about 60 fps; when nothing moves, there is no timer and no CPU use.

Measured on the Linux build machine with `anim-preview` (16.4 s scene, 491
frames at 1920x1080, scale 1.5; **not on Windows and not on Core Duo-class
hardware**):

| | p50 | p95 | max |
|---|---|---|---|
| Canvas animator per frame (all animating elements) | 0.01 ms | 1.4 ms | 3.4 ms |
| HUD render per frame | 0.6 ms | 1.7 ms | |

`glide --selftest` on Windows now reports "pen animation frame" timings on
the PC it runs on.

## Wake word: "Glide, ..."

Settings, **Listening**: *Say "Glide" to talk (mic stays on)*.

- The mic stays open. The local voice detector decides when someone is speaking, so silence costs nothing and nothing leaves the PC.
- When speech is detected it is streamed to Deepgram as usual. If the words do not start by calling Glide ("Glide, ...", "Hey Glide, ..."; common mishearings such as "Glyde" count), the HUD stays quiet and nothing is sent to Claude.
- After Glide answers, follow-ups without the name are accepted for a few seconds.
- Saying just "Glide?" makes it listen for the request.
- Talking while Glide works pauses it (as in every mode); if the words did not call Glide, it carries on.
- In every mode, a leading "Glide," is removed from the request.
- *Always listening (every word)* keeps the old behaviour without a wake word.

This is not an on-device keyword spotter. Speech near the microphone is sent
to Deepgram (and billed as speech-to-text time) before the name is checked.
On-device spotting would need a local acoustic model, which is a poor fit for
the target hardware. Pick *Conversation* or *Push to talk* if that matters to
you.

## Preview

```bash
cargo run --release -p glide-hud --features preview --bin anim-preview -- out/
```

```bash
ffmpeg -f rawvideo -pix_fmt rgba -s 1920x1080 -r 30 -i out/frames.rgba -pix_fmt yuv420p out/preview.mp4
```

The scene is scripted (no Claude or Deepgram calls). It uses the same
renderer and animator as the app.
