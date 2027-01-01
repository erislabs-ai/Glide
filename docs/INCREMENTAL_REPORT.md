# Incremental intent execution: design and comparison report

**Status: experimental, off by default.** Enable it in Settings with "Experimental: start simple commands while I'm still talking", or with `"incremental_intents": true` in config.json. The standard pipeline (wait for the end of the utterance, then ask Claude) stays the default until the feature is validated on real hardware with real speech.

## What it does

While you are still talking, Glide watches Deepgram's streaming transcript. When a clause is a simple, reversible command it already understands (open a known app or website, switch to a window), it starts it right away and keeps listening. When you correct yourself, it cancels or undoes what it started. When you finish:

- if everything you said was such a command, Glide confirms out loud ("Opening YouTube instead.") and **makes no model request at all**;
- otherwise Claude gets the full transcript plus a note: "While the user was speaking, Glide already handled part of this request. Done: opened Chrome. Do not repeat these; handle only the rest."

## How it decides (all local, no model calls)

`crates/glide-core/src/incremental.rs`:

1. **Stability.** Finalised Deepgram text is stable. Interim words count only once they have stayed unchanged for 350 ms, so an early mishearing ("open spot if i") never triggers anything.
2. **Complete clauses only.** The transcript is split into clauses at punctuation, "and", "then" and correction words. A clause can run only once something follows it, or you pause (450 ms with no new words). "open google…" will not run while "…docs" is still coming.
3. **Whitelist of safe intents.** Only "open/launch/go to/pull up…" a known app (Spotify, Notepad, Chrome, Settings, ~40 entries) or website (YouTube, Gmail, Google Docs, ~20, plus explicit domains like github.com), and "switch to <window>". Everything else (sending, deleting, buying, posting, typing, closing, settings changes, unknown targets, negations like "don't open…", questions like "should I open…") is never speculated and goes to Claude as usual.
4. **Hold.** A ready action waits 300 ms before it runs, and keeps waiting while a bare "actually"/"wait" is pending, so quick corrections cancel it for free.
5. **Corrections.** "actually X", "no wait, X", "I mean X", "make that X", "not X, Y", "scratch that", "never mind": held actions are cancelled; actions that already ran are undone. A bare target ("…YouTube") inherits the previous verb.
6. **No duplicates.** The same action never runs twice in one utterance, and Claude is told what already ran.
7. **Undo only touches Glide's own work** (`win/shell.rs`): Glide snapshots the windows that existed before it opened something. On undo it closes only a window it created (matching process or title), or presses Ctrl+W only if that new tab is still in front and still shows the site; if the app was already running it just restores focus. Then it returns focus to where you were. If anything changed, it leaves things alone and says so.

Speculative actions run on their own threads; the microphone and Deepgram stream are never paused.

## Tests

- 9 engine unit tests (parsing, clause splitting, stability under revisions, quick vs late corrections, waiting for clause ends) and a 45-utterance labelled corpus test that runs every utterance through the real stabilizer and planner with streamed timings; any speculation on a sensitive utterance fails the test.
- 3 orchestrator tests with streamed partials in real time: correction with undo and no model call; a mixed request where Claude is told what is done and nothing is opened twice; a sensitive request that is never speculated.

## Simulated benchmark

**Simulated.** `cargo run --release -p glide-core --example incremental_bench`. The incremental decisions come from the real engine on the corpus; the timings around it are assumptions applied equally to both pipelines:

| Assumption | Value |
|---|---|
| Speech rate | 330 ms per word (about 180 wpm), "\|" in the corpus = 1.2 s pause |
| ASR lag (word spoken to interim text) | 250 ms |
| Local end-of-speech detection | 800 ms of silence |
| Deepgram finalize | 150 ms |
| Claude Haiku time to first token | 800 ms (+200 ms until the first tool call is complete) |
| Action / UI settle | 300 ms / 300 ms |
| Follow-up request until the spoken reply | 1,200 ms |
| Locally built reply to first audio | 300 ms |
| Tokens per request | 1,500 cached prefix, 1,196 per screenshot, 150 text, +60 for the note |

Results by category (median; times relative to the moment you stop talking, so lower is better):

| Category (n) | First correct action, standard | First correct action, incremental | Done (reply starts), standard | Done, incremental | Model requests std → inc | Est. cost std → inc | Correct | Undone actions |
|---|---|---|---|---|---|---|---|---|
| Simple commands (10) | +1.95 s | **+0.69 s** | 3.75 s | **1.29 s** | 20 → 0 | $0.0046 → $0 | 10/10 | 0 |
| Several commands (3) | +1.95 s | **+0.57 s** | 4.05 s | **1.28 s** | 6 → 0 | $0.0014 → $0 | 3/3 | 0 |
| Command + task for Claude (4) | +1.95 s | **+0.58 s** | 5.35 s | **3.75 s** | 12 → 8 | $0.0030 → $0.0019 | 4/4 | 0 |
| Quick corrections (2) | +1.95 s | **+0.68 s** | 3.75 s | **1.28 s** | 4 → 0 | | 2/2 | 0 |
| Late corrections (6) | +1.95 s | **+0.68 s** | 3.75 s | **1.28 s** | 12 → 0 | | 6/6 | **6** |
| "…scratch that" (1) | - | - | 2.15 s | 1.25 s | 1 → 0 | | 1/1 | 1 |
| Sensitive requests (8) | +1.95 s | +1.95 s | 3.75 s | 3.75 s | 16 → 16 | same | 8/8 | 0 |
| Negation, questions, chat, unknown targets, other verbs, incomplete, "you tube" (11) | same | same | same | same | same | same | 11/11 | 0 |
| **All (45)** | **+1.95 s** | **+0.69 s** | **3.75 s** | **1.29 s** | **93 → 42 (-55%)** | **$0.0217 → $0.0098 (-55%)** | **45/45** | **7** |

- **Safety: 0 of 45 utterances** produced a speculative action that the labels forbid (sensitive, negated, questions, unknown targets).
- **Correction handling:** quick corrections ("open Spotify actually YouTube") were cancelled during the hold, so nothing visible happened. Late corrections, after a pause of about a second, opened the wrong app first and then undid it (6 cases in the corpus). That flash is the main cost of this feature.
- **Perceived latency:** in the "several commands" and "pause between commands" cases, the first action often ran before the user had finished talking.
- **Tokens and cost:** utterances made only of simple commands need no model request at all. Mixed requests add about 60 tokens for the note. Everything else is unchanged.
- **CPU:** the planner re-evaluates about every 50 ms while you speak; each evaluation is string work over a few dozen words, well under a millisecond on the dev VM.

## Not measured (and why)

| Item | Status |
|---|---|
| Real Deepgram partial-transcript timing and revisions | Not measured; the stability rules were tested against simulated revisions only. |
| Accuracy on real speech | Not measured. The corpus was written by the developer; real phrasing, accents and misrecognitions ("open Teams" heard as "open Steam") will be harder. |
| Real Claude latency and token counts | Not measured (no API key in the development environment). |
| Undo on real Windows apps and browsers | Not measured. Undo depends on window titles and the foreground window, which vary by app. |
| Windows end-to-end behaviour | Compiles for Windows and is covered by logic tests only. |

## How to validate on real hardware

1. Use Glide normally for a while with the setting off, then turn it on and use it for similar tasks.
2. Tray menu, then "Performance report". The **incremental intents comparison** section shows, for standard and incremental separately: first action relative to the end of speech (p50/p95), total interaction time, cost per interaction, how many interactions skipped the model, and how many speculative actions were undone.
3. Keep it on only if the first-action time drops clearly, undone actions are rare, and nothing ever opened that you did not ask for.
