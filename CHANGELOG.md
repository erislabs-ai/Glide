# Changelog

## 0.8.2
Found on a Windows 10 PC with WO Mic, where 0.8.1 heard nothing; the fix is **not** yet tried there.
- **Fixed: Glide listened to the wrong device.** It always opened Windows' default recording device. With WO Mic (or another virtual or USB microphone) that is often still the sound card's Line In, so Glide sat there "Listening" to an empty jack. If the default is not a microphone and a real one is connected, Glide now uses the real one.
- **New setting: Microphone.** Pick the device yourself, or leave it on Automatic. A change takes effect right away. If your choice is unplugged, Glide uses the automatic one until the next time it opens the microphone with yours connected.
- **Settings fits small screens.** The window is shorter and opens with the Save button on screen, also at 1366x768.
- `--selftest` lists the recording devices and which one Glide uses. `glide.exe` shows its real version in Explorer (it still said 0.5.12).
- **The app and installer icons match the mascot.** They still showed the old ghost; the tray icon was already right.

## 0.8.1
Tested with a virtual microphone under Wine; **not** yet on a real Windows PC.
- **Fixed: "Listening", but hearing nothing.** If the microphone needed more than 1.5 seconds to start (Bluetooth headsets often do), or dropped out once, Glide switched it off for good and still said "Listening". It now waits, and opens it again after a dropout.
- **Fixed: missed words when you start talking right away.** If you were already speaking as the microphone opened, Glide could take your voice for background noise.
- **It tells you when it can't hear you:** "Mic is silent" or "No mic sound", with the name of the microphone Windows gave it. Details are in `%LOCALAPPDATA%\Glide\glide.log`.

## 0.8.0
Tested with recorded and synthesised speech; **not** yet with a real microphone on Windows.
- **Voice works without internet.** If Deepgram can't be reached, or drops out mid-sentence, Glide understands you on the PC and keeps what you already said. Simple commands (open apps, YouTube) work fully offline; anything that needs Claude still needs the internet.
- **No Deepgram key needed for voice** any more, in English. With a key, Deepgram stays the default because it is more accurate.
- **New setting:** "Always recognise speech on this PC". Free, and your voice is not sent to Deepgram.
- Uses Telegram's TinyASR. The download grows by about 30 MB; the model is only in memory while it is needed.
- `--selftest` checks on-device speech and reports its speed.

## 0.7.0
Tested with scripted conversations; the web search and the new reply style have **not** run against the live API yet.
- **Eye tracking is gone.** The 0.6.0 experiment was not good enough. The code, the models, the camera access and the saved calibration are removed, and the program is back to its old size.
- **Real research.** Glide can search the web and read pages in the background, compare sources, keep notes and answer with where it found things. Say "google it" and the Google results also open in your browser. Each search costs about 1 cent on your Anthropic account.
- **Long jobs.** Up to 120 steps instead of 40, and it no longer gives up after a few slow ones. Near the limit it answers with what it has. Interrupting or correcting it keeps everything it found so far.
- **It remembers the conversation.** The last 30 exchanges (was 12) with its own answers: they used to be cut to 60 characters after four messages. Research notes stay for follow-up questions. Still only in memory, gone when Glide closes.
- **Talks like a friend.** Short, casual answers. It thinks privately instead of in the reply, so no more "The user said this, so I should...", and anything like that which slips through is not shown.
- **Knows when to shut up.** If you were talking to someone else, it stays quiet and forgets it.
- **Settings:** "Permissions" is now "Ask for permission", with **Never ask (full access)**.

## 0.5.12
- **The fluffy round mascot is back:** the white rosette with the black cursor (from before 0.5.1) replaces the ghost in the HUD. While Glide thinks or acts it spins a bit, pauses, then spins a bit again, and it always comes to rest in its usual pose.

## 0.5.11
Review fixes and the first Glide 6 step. 207 automated tests pass; not yet run on Windows.
- **Typing goes only where it should.** Before the first character, Glide confirms the field you're typing into is a normal (non-password) field in the window you approved. It re-checks between chunks and stops if focus moves, another window comes forward, or the app freezes or stays busy. Glide doesn't type into password fields: it asks you to.
- **Safer screenshots.** If Glide can't confirm whether a password field has focus, it withholds the image instead of sending it unmasked. Zoomed crops are masked too.
- **Clearer stops.** Windows that run as administrator are reported ("Windows doesn't let me control it"), not retried. Frozen Store apps are detected. Local "the one above" clicks get the same last-moment checks as everything else.
- **Plans for long requests.** For requests with three or more parts, Claude makes a short step list. Each step needs proof on screen, Glide won't call the request finished while steps are open, and it stops with "I'm stuck on step N" instead of looping.

## 0.5.10
Fixes from an independent review of 0.5.9, plus local references, volume and scrolling, and verified tab closing. Tested deterministically (195 tests); the Windows parts compile for x64 and x86 but have **not** run on a real PC.
- **Re-checked right before every input.** Just before a click or keystroke is sent (after the pointer glide and any "Allow?" confirmation), Glide checks again that the app takes input, that the same window is in front and that the target area hasn't changed. Any failure means nothing is sent and Claude sees the current screen. Long text is typed 24 characters at a time, stopping if the app freezes mid-typing so nothing piles up.
- **Window identity.** "The other Chrome" is decided by process. A Notepad file named "Chrome notes" never counts as Chrome. The rest of the request is bound to the window Glide switched to: if another window comes to the front, nothing is clicked, typed or closed.
- **Goal-specific completion.** A `finish` that expects a change needs the change where Glide acted. A clock or an ad changing elsewhere no longer counts as success.
- **No speculative desktop input.** Nothing on the desktop happens before your final words. Simple commands run on the final transcript (0.5.2–0.5.9 could open an app while you were still talking, then undo it). Claude may still start thinking early; its actions stay held until the words match and the screen hasn't changed.
- **"No, the one above" / "the fourth one, Muhammad."** Resolved locally against the window's real controls (UI Automation, ids scoped to the window). Glide acts only on a single clear match. Close, send, delete and buy controls always go to Claude and its confirmation rules. A local click counts only if the screen changes at that control; otherwise Glide says nothing changed. Colours and anything unsure go to Claude.
- **Volume, mute, scroll** run locally and are checked. The volume is read back from the audio device: no blind mute toggle, and a key that did nothing is reported. A scroll must visibly move the screen.
- **Verified tab closing.** When Glide closes something, it compares the tab strip before and after. Claude is told exactly which tab went and that the rest are intact, or warned plainly if more than one disappeared.
- Build: enabled two more feature flags on the existing `windows` crate (audio endpoint volume). No new dependencies.

## 0.5.9 (Glide 5.9)
Apps that hang, and "the other window". Tested deterministically (180 tests); the Windows parts compile but have not run on a real PC.
- **Frozen, slow and crashed apps.** Right before each action, Glide checks whether the app in front can take input. It uses Windows' own signals: the hung-window flag, the "(Not Responding)" ghost window, a 50 ms ping, the busy cursor and the crash-report dialog. Glide only checks right before it acts, never while idle, and makes no model calls to do it.
  - *Slow or loading* (the screen keeps changing): Glide waits quietly, then acts.
  - *Frozen* (Windows says hung, or busy with a still screen for 8 s): nothing is clicked or typed, so no input piles up behind the freeze. After 2.5 s the pill says "Waiting for Chrome to respond", with Stop.
  - *It recovers:* Glide doesn't continue blindly. Claude gets the current screen, told nothing was sent during the freeze, and carries on from the last step it can see finished.
  - *It stays stuck* (30 s) *or crashed:* Glide stops and says so in its own words, with options (try again, or close it yourself). Glide never closes, kills or restarts an app.
  - A `finish` check is never accepted while the app isn't responding. Switch: `app_health_guard`. `glide --selftest` shows the state of the app in front.
- **"Switch to the other Chrome."** Windows are now tracked as identities (handle and app), not just titles. With one other Chrome window, Glide brings it forward itself and checks it is in front. Anything else you asked ("…and close it") goes to Claude, told which window is now in front. With several, Glide asks which one by title and does nothing until you answer.
- The report counts how often an app froze before an action, and whether it recovered.

## 0.5.8 (Glide 5.8)
Trust and immediate feedback. Tested deterministically: 165 tests, including all 220 reference cases. Not yet run on Windows or against the live API.
- **Fixed: the screenshot taken while you speak was almost always thrown away.** Its freshness check compared two thumbnails made by different scalers, which never match on text, so Glide took another screenshot after you stopped talking (25 of 30 requests in your report). Both now come from the same scaler. `glide --selftest` shows how far the old pair disagreed on your screen.
- **No more double closes.** Close, send, delete, buy and similar controls are clicked at most once per spot per request and never double-clicked. Ctrl+W and Alt+F4 are pressed at most once per look at the screen. If Claude asks for a repeat, Glide refuses and tells it why.
- **Faster, quieter simple requests.** For a simple request like "open Notepad", Claude can end its turn with `finish`. Glide checks the result itself (the window is in front, or the screen changed) and stops without a second request. If the check fails, Claude sees the screen and carries on. Glide never claims a success it didn't see. Switch: `verified_finish`.
- **Silent routine actions.** "Done.", "Opened Chrome." and similar narration after an action are no longer shown or spoken. Answers, questions and problems still are. Switch: `quiet_routine_replies`.
- **Better memory of the conversation.** Glide keeps your last 12 requests word for word (it used to cut them short and keep 6) and the names and positions of what it clicked. "What did I say two lines ago?" and "show that again" are answered instantly from memory with no model call. If it doesn't have what you ask for, it says so.
- **Follow-up resolver.** A local resolver for "the one above", "the fourth one, the green one", "the other Chrome window" and similar follow-ups. It acts only on a unique match and asks a specific question otherwise. It passes all 220 synthetic cases in the research pack. Connecting it to the live screen comes in 0.5.9.
- **Early starts check the screen.** If Flux's early guess started Claude and the screen changed before your final words, the early answer is thrown away and Claude looks again.
- **Replies you can read.** A reply stays at least 5 s, longer for longer ones (about 3 words a second, up to 20 s). Long answers are shown a page at a time instead of growing past the screen. Say "keep it" to pin a reply and "remove it" to clear it.
- **Canvas.** A new `grid` element draws boards such as tic-tac-toe with square cells. Table cells wrap instead of being cut off. Rows sent as plain text are accepted. A removed label can be put back where it was.
- **Pause cue.** When you stop talking, the Listening pill stays and its voice bars settle into calm dots, instead of disappearing into a loading-style float. The ghost floats only while Glide acts.
- **Cost report.** `glide --report` now shows billed speech-recognition seconds and spoken characters per interaction. Fixed: spoken-reply characters were counted twice on the local-command path.

## 0.5.7
Toward a more responsive, more reliable loop. Tested with deterministic tests and live single-step Claude API runs on a cloud VM. Real Windows timing is still to be measured.
- **Glide learns from you**: when it can't find something and you tell it where it is ("the contrast button is under Image"), it saves a short note and uses it the next time you ask for something related. Notes are saved only from your own words in that request, never from text on screen, and anything that looks like a password, code or email is refused. Notes live in `memory.json`; the tray item "Forget what Glide learned" clears them, and `learn_from_user` turns learning off. Live check: Haiku saved the hint 5/5 when taught and 0/5 when on-screen text tried to plant one.
- **Faster first request after a break**: cache pre-warm is now on by default (it was an off-by-default experiment). Measured live: first token on a cold cache p50 962 ms → 429 ms pre-warmed (n=10 each). It only fires when you start talking after 4.5+ minutes without a request, never while idle. Existing settings are moved over (config v8).
- **Critical-path timing**: each interaction now records correlated marks (names and times only, never words, audio or images), from the last voiced frame or a typed request's start to the model's acknowledgement of the first action. `glide --report` adds a per-interaction critical-path section (p50/p95 with n, spoken vs typed, end-to-end separately), with screenshot age and how often capture landed on the critical path.
- **Fixed: typed requests were timed from an earlier spoken request**, and could be offered a leftover screenshot from it. Typed requests now have their own timeline; screenshots are bound to their utterance.
- **One UI Automation lookup per click** (there were two: safety check and label), started while the pointer glides to the target instead of before it.
- **Password-field check during the screen grab** instead of after it.
- **Fresher first screenshot**: when you stop talking, Glide checks whether the screen changed since the pre-capture and, if so, captures again in the background.
- **Stale-screen guard**: if the area around a click target changed after the screenshot Claude used (a page still loading), Glide doesn't click. It sends the current screen with the reason and skips the rest of that turn (at most twice per task).
- **Take over with the mouse**: moving the mouse yourself during a task stops Glide.
- **Fixed: Glide's own clicks could land on its HUD** (the HUD is hidden from screenshots, so Claude can aim at things under it). The HUD is now click-through for a moment around such a click.
- Requests to Claude Sonnet 5.5 use the thinking-off form it accepts (for comparisons; Haiku 5.5 stays Glide's model).
- New switches in config.json for before/after measurement: `pipeline_overlap`, `stale_screen_guard`, `stop_on_user_mouse`, `learn_from_user`.
- `model_compare` example: a matched Haiku 5.5 vs Sonnet 5.5 single-step benchmark on synthetic screens (live, billable; needs your key), with `--sizes`, `--remember` and `--fresh` (uncached screenshots). Run here: both models 40/40 correct; first valid action p50 698 ms (Haiku) vs 1761 ms (Sonnet). Screenshot size (1280 to 768 wide) made no difference to Haiku's first-token time. Haiku stays Glide's model.

## 0.5.6
- **Fixed: Glide could stop hearing you** (it kept animating but never answered, while typed requests still worked). Causes found and fixed:
  - The speech connection counted its own outgoing audio as proof it was alive, so a connection that died silently (PC asleep, router dropped an idle link) was never noticed. Liveness now counts only what Deepgram sends back. The connection is pinged after 4 s of silence and replaced if there's no answer within 4 s.
  - After a turn was abandoned mid-sentence, Glide dropped Deepgram's messages "until that turn ended". If that end never came, every later request was ignored. Now only the abandoned turn's own messages are dropped (matched by Flux's turn index), and for 3 s at most.
  - Writes to a dead connection could block the speech thread for good; they now time out after 3 s.
  - If Deepgram doesn't end a turn within 3 s of being asked, Glide reconnects.
  - New safety net: if a request gets no final transcript in time, Glide uses the words it already heard, or quietly goes back to listening, and resets the connection. A dropped connection no longer throws away words already heard.
  - The microphone reopens itself if it goes silent for 1.5 s (sleep, headset disconnected, default device changed).
- **New mark**: the white ghost and royal-blue pointer, now in glass. The white fades into a see-through edge with a thin outline, the pointer sits in the middle, and there's no glow. New app and tray icons.
- **Glass pills** and a **live voice waveform** (five royal-blue bars) on the left of "Listening".

## 0.5.5
Shorter, smarter waits after each action, without looking too early.
- **Background motion is ignored**: before acting, Glide notes which parts of the screen move on their own (a playing video, an animated ad) and judges "the screen has settled" by the rest. Clicking Like under a playing video now waits about 0.25 s instead of 2.5 s. A big change inside the moving area still counts, and so does the area going still (the video replaced by a page, or paused). Motion an action starts (pressing play) is set aside after 0.9 s. With more than half the screen moving (fullscreen video), Glide falls back to the 0.5.4 behaviour.
- **One wait per run of keystrokes**: typing and then pressing Enter no longer waits for the screen in between; keystrokes go to the same place in order. Clicks, Enter, Alt/Win shortcuts and anything else still wait before the next step.
- **Windows readiness signals**: while the busy or app-starting cursor shows, or the window is not responding, Glide keeps waiting (up to 2 s past the usual cap), so a slow app launch is no longer screenshotted before its window appears. A new foreground window or focus change counts as a change. These signals only ever make Glide wait longer, never shorter.
- **Faster sampling** in the first 0.6 s of a wait (every 25 ms, then every 40 ms as before).
- Each of these can be turned off in config.json (`settle_motion_mask`, `settle_chain`, `settle_os_signals`, `settle_fast_sampling`). The report shows time actually blocked waiting, chained keystrokes and fallbacks.
- `settle_bench` (simulated): each optimisation on its own and together against 0.5.4.

## 0.5.4
Faster speech finalisation, cheaper long tasks, and a report that shows where tokens and money go.
- **Deepgram Flux speech recognition** (Settings: "Fast speech recognition", on by default; unticked uses Nova-3 as before). One connection is opened when Glide starts and kept open with WebSocket pings; no audio is sent while idle. Each request reuses it, so the ~1.2 s connection wait is gone. Flux decides the end of your turn from the audio; its early "probably done" signal (EagerEndOfTurn) starts Claude straight away, with actions held until the final transcript confirms the words. If Flux hears you carry on (TurnResumed), that early request is dropped. Reconnects automatically; if a turn never ends (network trouble), Glide ends it itself.
- **Screenshots trimmed in one go**: up to 5 screenshots stay in a task, then the oldest are trimmed down to 2 in a single step, instead of rewriting the oldest one on every step. Earlier messages stay byte-identical between steps, so the prompt cache keeps hitting on long tasks.
- **Shorter history**: the last 4 exchanges are kept in full; older ones are abridged.
- **Performance report** (`glide --report`): input tokens split into uncached / cache write / cache read; cost split into model and speech; requests per interaction; before/after comparisons by speech engine, screenshot trimming, history mode and cache pre-warm; speculative early requests that were discarded; why each UI settle ended (quiet, no change, or the time cap).
- **Prices verified**: Haiku 5.5 $0.10/$0.50 per MTok, cache reads 0.1x, 5-minute writes 1.25x; Deepgram Nova-3 $0.0048/min (was $0.0077), Flux $0.0065/min, keyterms +$0.0013/min.
- **Experimental cache pre-warm** (config `cache_prewarm`, off): when you start speaking after more than 4.5 minutes without a request, a `max_tokens: 0` request writes the tools and system prompt to the cache while you talk. Never sent while idle; at most one at a time; the real request waits up to 400 ms for one in flight so the cache is not written twice. Off until `cache_bench` shows it is worth it.
- Benchmarks you run with your own keys: `cache_bench.exe` and `stt_bench.exe` (in `Glide-0.5.4-benchmarks-x64.zip`).

## 0.5.3
Less waiting for "thinking".
- **Claude starts while you pause**: when you stop at what looks like the end of a sentence, the request goes out at once instead of after the end-of-speech timer and the final transcript. Glide does nothing on screen until the final transcript confirms the words; if they differ, or you keep talking, the early request is cancelled and a new one starts. The model's first turn now overlaps the end-of-speech wait. (Written replies only; spoken replies wait for the final words.)
- **Smaller screenshots** (1024x576, was 1280x720): about 40% fewer image tokens per request, so Claude starts answering sooner and uploads are smaller. Existing settings on the old default are moved over.
- The connection to Claude is warmed at the start of every request (was at most once a minute).

## 0.5.2
- **Replies leave the way they arrive**: the pen's dot disappears 0.75 s after writing; about 2 s after a reply is written, the pen comes back and un-writes it from the right (slow start, fast finish) while the pill shrinks around it, then the pen shrinks away.
- **Fullscreen video no longer pauses**: Claude is told never to click a playing video (a click pauses it) and to use the player's keys (f for fullscreen, k or space to play or pause, m, arrows); Glide's Alt+C hotkey no longer lets a bare Alt reach the app under it (which could pull a browser out of fullscreen).
- Demo tooling: `demo-composite` layers Glide's real HUD, cursor and pen over a screen recording.

## 0.5.1
- **New mark**: Yune's ghost in frosted white with a royal-blue cursor, replacing the rosette. New tray and app icons.
- **Motion instead of words**: while working, the ghost floats and its hem ripples; the "Working" chip is gone. While listening, the ghost grows and shrinks with your voice. When work ends, the float finishes its cycle and the ghost comes to rest exactly as it started (no sudden stop); the mark's size eases between idle and active.

## 0.5.0
- **New defaults** (existing settings are migrated): talk hotkey **Alt+C** (was Ctrl+Alt+Space); starting simple commands while you are still talking is **on**; your own words are **not shown** under the mark (Settings: "Show my words while I talk").
- **Short, final replies**: only Claude's final words are written on screen; text between actions ("the page is still loading") is never shown, and Claude is told not to write progress updates and to reply in a few words unless you asked a question.
- **Reply centred under the mark**: the pill grows out from the middle to both sides as it is written.
- **Permissions** (Settings): *Always ask*, *Ask once for each kind of action* (sending, purchases, deleting, installing, settings, watching the screen; remembered until Glide restarts) or *Full access* (never asks; Claude is told not to ask). Saying "yes", "yeah go ahead", "sure", "allow" or "no" answers a question as well as the buttons do.
- **Talking during a task pauses it**: Glide holds at its next step and listens. Noise or "um" and it carries on; "stop" stops it; anything else goes to Claude together with the earlier request, so it can change course or, if you were talking to someone else, continue.
- **Rock-paper-scissors and similar games**: Claude gets a play-by-play for camera games (label players, scoreboard, judge each round once, write the winning throw, faster observation updates).
- With speculative commands on, "open YouTube ... and play The Weeknd" now also opens the results straight away.

## 0.4.1
Speed and reliability, from first-week testing.
- **Instant commands** (on by default; Settings checkbox): simple requests run locally the moment Glide has the transcript, with no model call: "open YouTube", "YouTube" on its own, "can u youtube yt", "google weather in Paris", "search YouTube for lofi". For "open YouTube and play The Weeknd" (or "play X on YouTube", "play X on Spotify") the search results open at once and Claude is asked only to play the first match, and is told what is already done.
- **Stops after the first step**: Claude is now told to finish every part of a request before replying, and to go straight to search URLs instead of clicking through sites.
- **Garbled speech**: Claude is told to work out the most likely meaning and act, instead of asking about wording or "undefined" terms.
- **End of speech**: Glide waits longer when you pause on a word like "and", "the" or "play", and less after a finished sentence. If you add "and play X" right after a request, it is joined onto that request instead of becoming a separate one.
- **Less waiting**: on-screen mode no longer writes text before acting; the wait for busy pages to settle after opening something is capped at 3 s (was 5 s); after an instant command, Claude's first screenshot waits for the page to load instead of costing an extra turn; the pen writes a little faster.

## 0.4.0
- **Replies written on screen** (new default): Glide writes its answer in a small pill under the mark behind a pen instead of speaking. Settings, Replies: written on screen, spoken, or both. The reply is an editable canvas element ("make it red" restyles it); text after an action replaces the previous reply; old replies clear when new work starts and fade after a few seconds.
- **Pen animation** for everything on the canvas: the pen pops in, text writes on glyph by glyph while the pill grows, the pen settles into a resting dot and then shrinks away; edits rewrite only what changed; shapes draw along their stroke; panels fade in and crossfade; moves glide; removals fade. One engine (`glide_hud::anim`) drives the Windows overlay and a new `anim-preview` video tool.
- **Ink that adapts to the background**: labels and text default to bare ink, dark on light content and white on dark, chosen from a tiny screen sample.
- **HUD chip** labels crossfade and the pill eases to its new width; "Thinking" now reads "Working".
- **Wake word**: new listening mode "Say Glide to talk" (mic stays on; only requests that start with "Glide" reach Claude, plus quick follow-ups). A leading "Glide," is stripped from requests in every mode.
- Self-test reports pen animation frame times. Details in docs/REPLIES.md.

## 0.3.0
- **Experimental incremental intents** (Settings toggle, off by default): simple reversible commands (open a known app or website, switch to a window) start while you are still talking; corrections cancel held actions or undo Glide's own speculative ones; if everything was handled locally, no model request is made; otherwise Claude is told what already ran. Sensitive, negated, questioned or unknown requests are never speculated. Report in docs/INCREMENTAL_REPORT.md; the performance report compares standard vs incremental on real usage.

## 0.2.0
- **Screen canvas**: Claude can draw text, labels, arrows, lines, rectangles, circles, highlights, freehand paths, cards, counters, tables and scoreboards on the desktop, update them by id ("make that bigger and bold"), anchor them to windows or on-screen objects, and remove them. Native per-element click-through layered windows, excluded from screen capture, multi-monitor and DPI aware. Tray menu: "Clear screen drawings".
- **Observation mode**: for ongoing visual tasks (keeping score, following people with labels). Requires your permission each time it starts, shows a "Watching" chip and a frame around the screen, looks only when the screen changes (adaptive, rate-limited, 15-minute limit), tracks labelled objects locally between model calls, and stops instantly with the stop button or Ctrl+Alt+Esc.
- **Experimental screenshot deltas** (off by default): send only the changed parts of the screen after actions. Simulated report in docs/DELTA_REPORT.md; a Settings checkbox enables masked mode for real-world comparison, and the performance report compares modes.
- Hanken Grotesk Bold added. Self-test measures tracking-region capture and canvas rendering.

## 0.1.1
- HUD now sits at the top centre by default. The mark stays fixed; the caption is a single line under it that shows the newest words and fades older ones out on the left, so nothing jumps around while you talk. The HUD is kept inside the screen when dragged near an edge.
- Writing in email: plain Enter in Gmail/Outlook no longer triggers a "this will send" confirmation (only Ctrl+Enter or the Send button does; plain Enter still asks in chat apps). This was cutting multi-line emails off after the first line.
- Claude is told how speech-recognition text looks (spoken email addresses, spelled-out letters and digits), to confirm unclear addresses, to write or rewrite text in one go, and that "format" means greeting, paragraphs and sign-off rather than bold.
- Speech: Deepgram keyterm boosting (configurable `stt_keyterms`), numerals, a slightly longer end-of-sentence pause (800 ms) and a more sensitive voice detector. Glide now says "Sorry, I didn't catch that" instead of silently doing nothing.
- Longer conversation memory for dictated text (500 characters per request in the summary).

## 0.1.0
- First build.
