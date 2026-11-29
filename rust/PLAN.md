# Khala Rust rewrite: plan

Goal: a Rust port of khala that keeps what makes it fast (streaming parallel
index, SIMD-assisted fuzzy scoring, incremental refinement ranker) and keeps
the behavior people rely on. It replaces the hand-written X11/Wayland/Win32
window code with egui/winit, and adds a ratatui terminal frontend that uses
the same app model.

## Methodology

1. **The C++ code is the spec.** Port behavior, not syntax. Where the C++ has
   a known bug (slow Escape: the quit path waits for the full scan; flicker:
   single-buffered drawing), fix it in Rust and note it, don't reproduce it.
2. **Freeze behavior before porting.** Generate golden data from the C++ build
   (fuzzy scores, highlight positions, config round-trips, state-machine
   transcripts). Every Rust crate must pass the goldens. This makes subagent
   output checkable without trusting it.
3. **Benchmarks are acceptance criteria.** Speed is the point of khala, so the
   C++ benchmarks (`indexer_benchmark`, `simd_benchmark`, ranker typing
   sessions) get Rust equivalents. A crate isn't done if it's measurably
   slower on the same machine and corpus.
4. **Interfaces first, then fan out.** Before any parallel work, the
   workspace, crate boundaries and public signatures (with `todo!()` bodies)
   are written and reviewed. Subagents fill in implementations against fixed
   interfaces; they don't design them.
5. **De-risk the reason for the rewrite first.** The rewrite exists because
   of window/platform jank. A frontend spike validates egui/winit on this
   machine *before* porting anything else.
6. **Subagents get narrow, testable tasks; the hard parts stay with the
   lead.** Mechanical ports with goldens (config, actions, app scanning,
   packed strings, the state machine) suit Sonnet subagents. The ranker's
   concurrency and the fuzzy scorer's exact float behavior are reviewed
   line by line by the lead or done by it directly.
7. **Isolation and review.** Each subagent works in its own git worktree on
   its own crate, so they can't conflict. The lead merges, runs the full
   test + bench suite, and reviews every diff before it lands.

## Target architecture

Cargo workspace at `rust/`, next to the C++ tree, which stays as the
reference and golden-data generator until parity is reached.

```
rust/
  crates/
    khala-core/      no UI, no platform windowing
      packed.rs        PackedStrings: Vec<u8> data + Vec<u32> offsets
      index.rs         StreamingIndex: Mutex<{chunks: Vec<Arc<PackedStrings>>,
                       generation, scan_complete}> + Condvar; IndexSnapshot
      indexer.rs       parallel streaming scan, cancellable (stop flag)
      fuzzy.rs         fuzzy_score_5 (scalar) + fast path via memchr
                       (memrchr for last '/', memchr2 for case-insensitive find)
      highlight.rs     fuzzy_match / fuzzy_match_optimal
      ranker.rs        StreamingRanker: refinement stack, top-k heap,
                       generation-aware, worker thread
      slot.rs          LastWriterWins<T> (Mutex<Option<T>> or arc-swap)
      config.rs        config.ini + theme .ini + commands/*.ini parsing,
                       serialization (same file format, same defaults)
      history.rs       history.txt load/save
      apps.rs          .desktop scanning (Linux), Start Menu (Windows)
      actions.rs       Command enum, process_command, file actions
      platform.rs      clipboard (arboard), open (open crate), run custom
                       command, autostart
    khala-app/       frontend-agnostic app model, port of ui.cpp
      state.rs         State, AppMode (FileSearch, ContextMenu, AppSearch,
                       CommandSearch, Error)
      input.rs         Key/Mouse input enum (frontend-neutral)
      update.rs        handle_input(&mut State, Input) -> Vec<Event>,
                       event -> Effect processing, ranker wiring
      layout.rs        item heights, visible range, pagination text
    khala-egui/      binary: eframe frontend, borderless/transparent/on-top
                     window, background mode via global-hotkey (X11, Windows)
    khala-tui/       binary: ratatui + crossterm frontend
  goldens/           generated from the C++ build, checked in
  tools/             C++ golden generators (small mains linked against src/)
```

Both frontends only translate their native input into `khala_app::Input`,
call `update`, and render `State`. All logic lives in `khala-app` and below.

Mapping notes:
- `parallel_for` becomes rayon. The C++ spawns threads on every call; a rayon
  pool removes that cost, so revisit `PARALLEL_REFINE_THRESHOLD` with benchmarks.
- Paths: store raw bytes on Unix (`OsStrExt`), UTF-16 to WTF-8 on Windows,
  matching `platform::push_path`. Never require UTF-8 paths.
- `std::variant` + `overloaded` maps to enums + `match`. `std::expected` maps to `Result`.
- Text rendering moves from Pango to egui's own text layout. Theme colors and
  font size carry over; the exact look (font, hinting) won't, and that's
  accepted.

## Status

- Phase 0: 0.1–0.4 done (2026-11-28). 0.5 (match-quality eval) open: needs
  real queries, see below.
- Phase 1: done (2026-11-28), all four tasks merged; 91 tests, clippy clean
  on Linux and Windows (Windows code compiled and linted, not yet run).
  Serial benchmarks on the dev machine (20 threads, warm cache):
  - Indexer, `/usr` (591k entries): Rust 243 ms, C++ 392 ms (1.6x faster).
  - Fuzzy scoring, ns/path on the golden corpus: Rust faster on every query
    except the dense 1-character case (`a`: 71 vs 61, +17%; `ma`: 57 vs 55).
    Typical: `readme` 68 vs 103, `srcutil` 54 vs 105, no match 21 vs 38.
  - Scorer bake-off: memchr port shipped. nucleo-matcher disqualified: its
    Unicode case folding changes the match set (1251 of 770k pairs differ,
    all non-ASCII queries) and it's 4-10x slower.
- Phase 2: 2A (ranker) done: port of the C++ refinement stack, 9 integration
  tests (ranker_test.cpp port plus reload-while-idle, pause/resume, request
  stress, prompt drop), 50 release + 10 debug repeat runs clean. Typing
  latency on a /usr index (591k paths), request to complete update: first
  keystroke 5.7 ms, extending 1-9 ms, backspacing < 0.1 ms (cached).
  2B (app model) merged: all 7 C++ input-handling transcripts match field by
  field; 31 unit/app tests including end-to-end file search and index
  reload with the real ranker (30 repeat runs clean).
- Phase 3: done (code), awaiting manual testing. `khala-egui` (28 tests,
  headless render of a real App) and `khala-tui` (20 tests, TestBackend).
  Neither binary has been run by an agent.

Notes for Phase 3 from 2B:
- After hiding the window for any reason, the frontend calls
  `App::on_hidden()`; Escape in background mode and the global hotkey come
  back as `FrontendRequest::ToggleVisibility`.
- The frontend loads the config and passes its warnings in
  `AppOptions::startup_errors`; `max_visible_items` starts at 10 until the
  first `Input::Viewport`.

- Phase 4: benchmarks done (below); user tested both frontends on GNOME
  Wayland and switched the Super+K shortcut to khala-egui and tmux
  `<prefix> f` to khala-tui (2026-11-28). Switch-over decision pending.

Phase 4 parity benchmark (2026-11-28, 20 threads, warm page cache).
`rust/tools/parity_bench.cpp` (`cmake --build build --target parity_bench`)
vs `cargo run --release -p khala-core --example parity_bench -- ROOT 5 20`,
compared with `rust/tools/parity_compare.py`. Same ignore list as the
user's config (`/proc`, `.git`, `node_modules`, ...). 5 index runs, 20
typing sessions of 28 keystrokes (typing, backspacing, three fresh
queries), 40 results requested, time from request to complete update.

| root `/` | C++ | Rust |
|---|---:|---:|
| index median | 1641 ms | 1015 ms |
| entries | 3,396,775 | 3,323,006 (no symlink duplicates) |
| keystroke p50 / p99 / max | 35 / 71 / 78 ms | 24 / 71 / 74 ms |
| fresh query p50 | 36 ms | 31 ms |
| refine/backspace p50 | 35 ms | 20 ms |
| RSS at end / peak | 480 / 481 MiB | 424 / 467 MiB |

| root `/usr` | C++ | Rust |
|---|---:|---:|
| index median | 386 ms | 241 ms |
| keystroke p50 / p99 | 5.6 / 14.9 ms | 3.0 / 11.9 ms |
| RSS at end / peak | 100 / 100 MiB | 60 / 65 MiB |

The p99 on `/` is the 2nd-4th character of very unselective queries
("co", "con": refining ~3M matches of "c"), 45-55 ms in both. Possible
follow-up: cap refinement work when the base match set is huge, or rank
the visible top first and count the rest after.

Symbol search (`:` prefix, `khala_core::symbols`): universal-ctags runs
once per session on a background thread, fed by `rg --files` (so
.gitignore applies; `target/`, `node_modules/`, `.git` always excluded),
JSON tags into an in-memory list (capped at 500k), ranked with the fuzzy
scorer on each keystroke (exact > prefix > fuzzy, functions/types before
constants before fields). Follow-ups: no on-disk cache; ranking runs on the
UI thread (fine up to ~100k symbols); not yet run against a real ctags by an
agent (none installed on the dev machine), only against JSON samples.
Custom sources (`sources/*.ini`, `;` prefix; README "Custom Sources"):
`khala-core/src/sources.rs` parses the files and runs each `list_cmd` on
a thread (lazily: mixed sources at start, the others on first `;`),
caching lists on disk for `refresh` seconds; `khala-app/src/sources.rs`
routes, ranks and mixes; `khala-tui/src/sources.rs` draws the tag column
and runs `preview_cmd` on its own worker. Items are keyed
`source:<name>:<id or title>` (`State::item_key`) for frecency.
Follow-ups:
- egui shows source items but no tag column, and runs actions detached
  (no terminal), so `ssh "$ID"` needs a terminal wrapper there.
- `list_cmd` isn't told the index roots (the projects sample scans `$HOME`).
- Killing a source on exit kills the shell, not its pipeline's children.

Follow-ups from Phase 3:
- `spawn_detached` uses null stdio, so terminal editors (`editor = vim`)
  can't work from khala-tui.
- `capture_stdout` (stdout_to_clipboard) inherits stderr, which draws over
  the TUI; should be piped or null.
- Actions run synchronously in `App::handle`; a slow stdout_to_clipboard
  command freezes the UI (both frontends).
- egui: `font_name` ignored (default egui font); highlights underlined, not
  bold; ✓/⟳/⚠ glyphs missing from default fonts (drawn/ASCII instead);
  input text doesn't scroll on overflow; ellipsis at the end, not middle.
- tui: colors from the terminal palette, not the theme; Ctrl+digit only with
  the kitty keyboard protocol.

Follow-ups from Phase 1:
- 1-character queries are ~17% slower than C++ (8 candidates scored per
  path). Cheap fix if it matters: fewer candidates for 1-2 character
  queries. Likely irrelevant with refinement and parallel ranking.
- Dropped custom-action hotkeys (reserved, duplicate) are silent, as in the
  C++ (it only logs). Decide whether to surface them as config warnings.
- No logging facility yet; modules use `eprintln!` for root errors only.
- `Exec` field codes in `.desktop` files: still the C++'s crude cut at ` %`.
- Manual checks (Linux and Windows): clipboard survives quitting, launched
  processes survive quitting, custom `editor`/`file_manager`, autostart,
  Start Menu scanning, data dir lookup in the install layout.

Git lens (`@`, experimental, TUI only; branch `feat/git-lens`):
- `khala-core/src/git.rs` runs `git status --porcelain=v2 -z`, `git diff
  --numstat -z` (staged and unstaged), `git log` and `git for-each-ref` on
  a background thread (like grep.rs runs rg); `khala-app/src/git.rs` makes
  the sectioned rows (headers are skipped by the selection);
  `khala-tui/src/git_lens.rs` draws them and builds the previews (diff,
  `git show --stat --patch`, branch log) on the preview worker, whose cache
  is now keyed by `preview::Target` (a path or a git target).
- Deliberately small: no commit, push, checkout UI. To remove it, delete
  those three modules and the `GitLens` arms/hooks they're called from.
- Not done: status markers (M, ??) on plain file search rows; the egui
  frontend shows the rows as plain items, without previews.

## Deliberate deviations from the C++

Collected from the module docs; each needs a Rust test of its own, since the
goldens follow the C++.

- Indexer is cancellable; quitting doesn't wait for the scan (`indexer.rs`).
- Indexer never descends into directory symlinks (indexes the link itself).
  The C++ follows them in its breadth-first phase, so with root `/` it
  indexes `/usr/bin`, `/usr/lib` etc. twice via `/bin`, `/lib` (~85k
  duplicates on Ubuntu).
- Windows: `\` counts as a path separator for the filename bonus
  (`fuzzy.rs`).
- Config and theme files: trailing `\r` stripped (`config.rs`).
- Ranker always sleeps on the index (`wait_for_change`), so a reload after a
  complete scan is noticed without a new request (`ranker.rs`).
- App model clears stale items when switching modes (e.g. leaving the
  context menu without cached results no longer leaves "Remove File"
  under the cursor), resumes the ranker on hide, and stops instead of
  waiting for the scan on index reload (`khala-app`).
- Cursor moves by characters, any printable text accepted (`update.rs`).
- Frontends hit-test; the app model gets item indices (`khala-app`).
- Stale ranker updates are ignored (`ranker.rs`, `khala-app`).
- Clipboard content must survive quitting on X11/Wayland (`platform.rs`).
- Frecency ranking (Rust only, `frecency.rs`, `khala-app/src/picks.rs`):
  opening a file or folder, running an app or a `>` command, and the TUI's
  `--emit`/`--print` picks are counted in `pick_log.txt` next to the
  history (`rank \t last_used \t key`; keys are absolute paths, `app:`,
  `command:`, `source:<name>:<id>`). Results get `8 * ln(1 + rank * decay)`
  added to their fuzzy score, at most 30 (decay ×4 within the hour, ×2 the
  day, ×0.5 the week, ×0.25 older); with the empty query (TUI) picks come
  first. An empty log leaves every score untouched. The log is re-read
  before each write and replaced by rename, so GUI and TUI can share it;
  the GUI re-reads it on hide. TUI: Ctrl+X forgets the selected item.
  `frecency=false` in `config.ini` turns it off (written only when off, so
  the saved config stays the C++'s). Cost: a Bloom prefilter per match;
  `cargo bench --bench fuzzy` shows +2% for `readme`, +17% for `a` in the
  worst case (20% of all paths in the log); a new pick or hide rescans
  the current query once, since the cached scores include the boosts.
  `khala-tui --record DIR` counts a visit without a UI; `shell/khala.zsh`
  runs it in the background from a chpwd hook (skipping `$HOME`), so cds
  outside khala rank too. `--dirs` indexes directories only
  (`ScanOptions::dirs_only`) and makes Enter cd: a zoxide-like jumper.

## Phases and subtasks

### Phase 0: groundwork (lead, sequential)
- 0.1 Workspace skeleton, CI on Linux and Windows (`cargo test`,
  `clippy -D warnings`, `fmt`). Cross-platform is a core requirement, so
  every phase must stay green on Windows, not just at the end.
- 0.2 Public interfaces for every module above, with `todo!()` bodies and doc
  comments stating the C++ function each one ports.
- 0.3 Golden generators in `rust/tools/` (C++), output to `rust/goldens/`:
  - fuzzy: corpus of ~50k real-ish paths × ~200 queries -> match/no-match
    (must agree exactly) and C++ rank of each match (reference only; scores
    may differ).
  - config: sample configs -> parsed values -> re-serialized text.
  - state machine: scripted input sequences -> resulting mode/input/
    selection/visible range/events per step.
- 0.4 **Frontend spike (go/no-go).** Minimal eframe window: borderless,
  transparent, rounded, positioned at the configured ratio, resizes to
  content, gets focus when shown from a GNOME shortcut, both as a native
  Wayland and an X11 client, and on Windows. Hide/show with global-hotkey on
  X11 and Windows. Measure cold start to first frame (goal: under 150 ms). If
  this fails, stop and rethink before porting anything.
- 0.5 Match-quality eval: ~50 (query -> file the user meant) pairs over a
  realistic tree, scored by mean reciprocal rank. Used to compare scorers
  and catch regressions; not a parity test.

### Phase 1: core leaf modules (parallel subagents, one worktree each)
- 1A `packed`, `index`, `indexer`: port + `indexer_test` + benchmark vs
  `indexer_benchmark`. Indexer takes a stop flag.
- 1B `fuzzy`, `highlight`: bake-off between (a) a port of `fuzzy_score_5`
  using memchr and (b) `nucleo-matcher`. Hard requirements for both: same
  match/no-match decisions as the C++ (subsequence, case-insensitive), so a
  longer query can only remove matches (property test), and speed within
  5% of C++ on `simd_benchmark`'s corpus, or faster. Pick by speed first,
  then by the quality eval (0.5).
- 1C `config`, `history`: goldens for parse and round-trip, all themes and
  shipped `commands/*.ini` parse.
- 1D `apps`, `actions`, `platform`: port behavior; unit tests where possible,
  manual checklist otherwise (clipboard, open, custom command env vars).

### Phase 2: ranker and app model
- 2A `ranker` (lead, or subagent with line-by-line lead review): port of the
  refinement stack, generation handling and wake-ups; port `ranker_test`
  (full-scan oracle) and add a loom or stress test for wake-up races.
- 2B `khala-app` (subagent): port `ui.cpp` state machine against the
  state-machine goldens; wire ranker + LastWriterWins results.

### Phase 3: frontends (parallel subagents)
- 3A `khala-egui`: build on the spike; render State; double-buffered by
  construction. Background mode, history, context menu, hotkeys shown in rows.
- 3B `khala-tui`: same features minus background mode; fzf-like layout.

### Phase 4: parity and switch-over (lead)
- Side-by-side benchmark table C++ vs Rust (index time for `/`, typing
  session latency p50/p99, memory).
- Manual behavior checklist from README (modes, prefixes, keys, custom
  commands, config overwrite on exit).
- Decide: switch default, keep C++ until Windows is verified, delete C++.

## Acceptance criteria per subagent task
- Builds; `cargo test` and `cargo clippy -D warnings` clean in its crate.
- Goldens pass (where applicable), benchmark within 5% of C++ or faster.
- No changes outside its crate or interface signatures changed only with a
  note explaining why (lead decides).
- Short report: what was ported, deviations from C++, open questions.

## Decisions
- `rust/` workspace in this repo, on the `rust-rewrite` branch.
- Linux (X11 + Wayland) and Windows from the first milestone.
- Wayland sessions run khala as a native Wayland client (global shortcut
  via the desktop, as today). X11 is for real Xorg sessions only; XWayland
  is not a target (see spike results).
- Fuzzy scores may change: speed is the priority, match quality is welcome
  but secondary. Match/no-match semantics stay the same.

## Spike results (0.4, 2026-11-28, GNOME on Wayland, two monitors)

- Native Wayland: works well. Focus, typing, transparency, resizing; no
  flicker. Window placement is up to the compositor (Wayland can't position
  windows; GNOME has no layer-shell).
- Startup: ~45 ms to the first frame, ~60 ms to the second (warm cache).
- X11 via XWayland: not usable with winit 0.30 / eframe 0.37.
  - Positioning needs the primary monitor's desktop origin; egui only gives
    the monitor size. Fixed via XRandR (x11rb), like the C++ backend.
  - XIM: with `XMODIFIERS=@im=ibus` but no `ibus-x11` running, XCreateIC
    blocks winit's event loop forever ("not responding"). Worked around by
    setting `XMODIFIERS=@im=none` for our process on X11.
  - Focus: winit's `_NET_ACTIVE_WINDOW` uses source indication 1 without a
    timestamp, which GNOME rejects. Worked around by sending source 2.
  - Unresolved: winit receives no XInput2 events at all under XWayland
    (0 generic events while the server demonstrably sends XI2 FocusIn to the
    window), so it never considers itself focused and drops key input.
    Candidate for a winit bug report.
- Not yet tested: real Xorg session, Windows.
