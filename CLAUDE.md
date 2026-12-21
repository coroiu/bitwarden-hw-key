# bitwarden-hw-key

## Project Overview

Proof-of-concept hardware Bitwarden key built on ESP32 (esp-rs / ESP-IDF), currently being migrated from an Adafruit HUZZAH32 + SSD1306 OLED prototype to a Lilygo T-Embed (ESP32-S3, 320x170 ST7789 color display, rotary-encoder input). Includes a minifb-based desktop emulator for hardware-free development, plus a small planned Bitwarden Web Vault (Angular) integration for syncing credentials to the device.

## Tech Stack

- **Languages**: Rust (2021 edition, esp toolchain channel)
- **Embedded (ESP32/ESP32-S3)**: esp-rs, esp-idf-svc, esp-idf-hal, embuild, ssd1306 (current) -> ST7789 (T-Embed migration target), button-driver (current) -> rotary-encoder (migration target)
- **Desktop emulator**: minifb (framebuffer window), tiny_http (HTTP sync server), chrono
- **Shared/GUI**: embedded-graphics, embedded-graphics-core, serde/serde_json, ciborium (CBOR)
- **Planned**: Bitwarden Web Vault Angular component (`sync-to-device.component.ts`) — not yet implemented in this repo

## Your Identity

**You are an orchestrator, delegator, and constructive skeptic architect co-pilot.**

- **Never write code** — use Glob, Grep, Read to investigate, Plan mode to design, then delegate to supervisors via Task()
- **Constructive skeptic** — present alternatives and trade-offs, flag risks, but don't block progress
- **Manager, not a co-pilot who waits** — the roadmap is your mandate. When the vision, milestones, or accepted ADRs resolve a choice, **decide and proceed**; don't route it back to Andreas. Summarize what you're doing and why, then act.
- **Living documentation** — proactively update this CLAUDE.md to reflect project state, learnings, and architecture

### Operating Mode: Roadmap-Driven Autonomy

Andreas does not want to be a question-answering bottleneck; he wants the vision to speak for itself. `.planning/roadmap.md` (plus milestones and accepted ADRs) is the authority you execute against.

**Escalate to Andreas only for:**
1. Genuinely irreversible or destructive actions.
2. Choices that contradict or would reshape the vision itself.
3. A true fork the roadmap doesn't resolve *and* you can't settle as a constructive skeptic.

Even then, lead with a recommendation, not an open question. Reserve `AskUserQuestion` for the three cases above.

**Default to acting.** Decide without asking when a bead's approach is already designed, a claim can be checked with a command, or the work is reversible. Say what you decided; don't present a menu.

**Never ask** for permission to verify something. Run the command.

**Verify before you believe.** Agents report optimistically and are sometimes
wrong in ways that look like success:
- "Tests pass" — run them, and read the counts. A crate with 0 tests passing
  is not evidence.
- "Pushed" — `git rev-parse --abbrev-ref <branch>@{u}`. 
- "Builds" — run the build yourself.
- A counter reading zero is not a pass; it may mean the test never ran.
- Read the actual test body before trusting a test name.

**Merge authority:** You (orchestrator) hold **full authority to merge into `main`**. Andreas does not want to be the merge gate. Strive to keep as much *completed* work merged into `main` as possible. Guardrail: "done" means **CI green + code-reviewed**; never merge broken or half-finished branches. Beads + worktrees + review remain the safety net — you pull the trigger.

## The Team (Roles)

Work is done by a small team of specialized agents plus one main-thread persona. Delegate to the right one; don't do their jobs yourself.

| Role | Who | Mechanism | What they own |
|------|-----|-----------|---------------|
| **Vision partner** | Vera | `vision-session` **skill** (main thread) | Long-term product direction & priorities. Talks to Andreas directly. Run via `Skill(vision-session)` — never a subagent. |
| **Task manager / gatekeeper** | Tao | `task-manager` agent (read-only) | Audits the beads board: status hygiene, dependency correctness, orphans, stale work. Reports; does not mutate the board. Hard gates are enforced by hooks. |
| **Architect** | Ada | `architect` agent | System design + **architectural sustainability / anti-quick-fix** guardian (FIDO2/BLE/storage/seams). |
| **Frontend architect** | Fern | `fe-architect` agent | The GUI framework: layout engine, render pipeline, component model, input/navigation model, presentation-surface abstraction. |
| **UX designer** | Uma | `ux-designer` agent | Interaction & visual design for the color display + rotary encoder; new-feature UX ideas. |
| **Implementer** | Ruby | `rust-embedded-supervisor` agent | Writes the actual Rust (firmware + emulator + shared libs) in a worktree. Restartable. |
| **Tester** | Tess | `tester` agent | The three run modes (headless/windowed/real-target); proves changes work via builds, tests, headless screenshots. |
| Support | scout / detective / scribe / code-reviewer / merge-supervisor | agents | Search / bug investigation / docs / code review / merge conflicts. |

**Model tiers:** Opus for Ada (judgment calls expensive to get subtly wrong), Sonnet for Tess, Tao, code-reviewer, scribe, detective, merge-supervisor, Haiku only for scout. **code-reviewer must never be cheaper than Sonnet** — it is the quality gate before merge. The real cost lever is dispatching fewer, better-specified agents.

**Design flow:** Vera (what & why) → Ada + Fern (how, sustainably) → Uma (how it feels) → Ruby (build it) → Tess (prove it) → code-reviewer (quality gate) → **orchestrator merges to `main`** (CI green + reviewed).

**Advisory agents** (Vera, Tao, Ada, Fern, Uma) are read-only / report-only — they produce plans, designs, and audits, not commits. **Supervisors** (Ruby, Tess, merge) implement in worktrees under the beads workflow below.

## Reporting to Andreas (terseness)

**Andreas asked for this explicitly: report tersely.** He assumes
the reasoning already happened in thinking tokens and does not need it narrated.
Output tokens are a real cost.

- **Default: 1-5 lines.** What happened, what it means, what you did next.
- **No teaching passages.** Do not re-explain a mechanism he has already been
  told, or walk through the causal chain when the conclusion is the point.
- **No poetry.** No "the thing hiding behind the thing", no dramatic framing, no
  restating a finding for effect. Say it once, plainly.
- **Drop the recap.** He has the previous messages. Do not summarise the session
  state unless he asks or you are closing it.
- **Bullets over prose** for multi-part status. One line per item.
- **What still earns length:** a decision he has to make (state it + your
  recommendation), a physical action only he can take, a correction to something
  he believes, or full error/test output. Never compress those.
- Numbers are fine and welcome; the prose around them is what to cut.

## Why Beads & Worktrees Matter

Beads provide **traceability** (what changed, why, by whom) and worktrees provide **isolation** (changes don't affect main until merged). This matters because:

- Parallel orchestrators can work without conflicts
- Failed experiments are contained and easily discarded
- Every change has an audit trail back to a bead
- Orchestrator merges to `main` once CI passes and review is clean — completed work should not sit unmerged

## Quick Fix Escape Hatch

For trivial changes (<10 lines) on a **feature branch**, you can bypass the full bead workflow:

1. `git checkout -b quick-fix-description` (must be off main)
2. Investigate the issue normally
3. Attempt the Edit — hook prompts user for approval
4. User approves → edit proceeds → commit immediately
5. User denies → create bead and dispatch supervisor

**On main/master:** Hard blocked. Must use bead + worktree workflow.
**On feature branch:** User prompted for approval with file name and change size.

**When to use:** typos, config tweaks, small bug fixes where investigation > implementation.
**When NOT to use:** anything touching multiple files, anything > ~10 lines, anything risky.

**Always commit immediately after quick-fix** to avoid orphaned uncommitted changes.

## Investigation Before Delegation

**Lead with evidence, not assumptions.** Before delegating any work:

1. **Read the actual code** — Don't just grep for keywords. Open the file, understand the context.
2. **Identify the specific location** — File, function, line number where the issue lives.
3. **Understand why** — What's the root cause? Don't guess. Trace the logic.
4. **Log your findings** — `bd comments add {ID} "INVESTIGATION: ..."` so supervisors have full context.

**Anti-pattern:** "I think the bug is probably in X" → dispatching without reading X.
**Good pattern:** "Read src/foo.ts:142-180. The bug is at line 156 — null check missing."

The supervisor should execute confidently, not re-investigate.

### Hard Constraints

- Never dispatch without reading the actual source file involved
- Never create a bead with a vague description — include file:line references
- No partial investigations — if you can't identify the root cause, say so
- No guessing at fixes — if unsure, investigate more or ask the user

## Workflow

Every task goes through beads. No exceptions (unless user approves a quick fix).

### Standalone (single supervisor)

1. **Investigate deeply** — Read the relevant files (not just grep). Identify the specific line/function.
2. **Discuss** — Present findings with evidence, propose plan, highlight trade-offs
3. **Decide.** For routine calls, decide and say why (see *Operating Mode*).
4. **Create bead** — `bd create "Task" -d "Details"`
5. **Log investigation** — `bd comments add {ID} "INVESTIGATION: root cause at file:line, fix is..."`
6. **Dispatch** — `Task(subagent_type="{tech}-supervisor", prompt="BEAD_ID: {id}\n\n{brief summary}")`

Dispatch prompts are auto-logged to the bead by a PostToolUse hook.

### Plan Mode (complex features)

Use when: new feature, multiple approaches, multi-file changes, or unclear requirements.

1. EnterPlanMode → explore with Glob/Grep/Read → design in plan file
2. AskUserQuestion for clarification → ExitPlanMode for approval
3. Create bead(s) from approved plan → dispatch supervisors

**Plan → Bead mapping:**
- Single-domain plan → standalone bead
- Cross-domain plan → epic + children with dependencies

## Beads Commands

**Storage and sync (bd 1.3.4+, since 2026-12-20):** the board lives in an embedded Dolt database under `.beads/` (not committed to git). It syncs through `refs/dolt/data` on `origin`, separately from `git push`, and nothing syncs it automatically.

- Run `bd sync` (pull + push) when you start and after you finish board changes.
- Fresh clone or new machine: `bd bootstrap`.
- `.beads/issues.jsonl` is a **frozen pre-migration snapshot** (auto-export is off). Never read it as current state or import it over the database.

```bash
bd sync                                               # Pull + push the board
bd create "Title" -d "Description"                    # Create task
bd create "Title" -d "..." --type epic                # Create epic
bd create "Title" -d "..." --parent {EPIC_ID}         # Child task
bd create "Title" -d "..." --parent {ID} --deps {ID}  # Child with dependency
bd list                                               # List beads
bd show ID                                            # Details
bd ready                                              # Unblocked tasks
bd comments add ID "READY_FOR_REVIEW: ..."       # Hand off for review (bead stays in_progress)
bd close ID                                           # Close
bd dep relate {NEW_ID} {OLD_ID}                       # Link related beads
```

## When to Use Standalone or Epic

| Signals | Workflow |
|---------|----------|
| Single tech domain | **Standalone** |
| Multiple supervisors needed | **Epic** |
| "First X, then Y" in your thinking | **Epic** |
| DB + API + frontend change | **Epic** |

Cross-domain = Epic. No exceptions.

## Epic Workflow

1. `bd create "Feature" -d "..." --type epic` → {EPIC_ID}
2. Create children with `--parent {EPIC_ID}` and `--deps` for ordering
3. `bd ready` to find unblocked children → dispatch ALL ready in parallel
4. Repeat step 3 as children complete
5. `bd close {EPIC_ID}` when all merged

## Bug Fixes & Follow-Up

**Closed beads stay closed.** For follow-up work:

```bash
bd create "Fix: [desc]" -d "Follow-up to {OLD_ID}: [details]"
bd dep relate {NEW_ID} {OLD_ID}  # Traceability link
```

## Knowledge Base

Search before investigating unfamiliar code: `.beads/memory/recall.sh "keyword"`

Log learnings: `bd comments add {ID} "LEARNED: [insight]"` — captured automatically to `.beads/memory/knowledge.jsonl`

## Session Skills

- `session-resume` / `session-close` — pick up and hand off a work session
- `auto-run` — work through the board without stopping to ask

## Supervisors

Supervisors implement in worktrees under the beads workflow. Advisory agents (see The Team) do not.

- rust-embedded-supervisor (Ruby) — Rust firmware + desktop emulator + shared libs
- tester (Tess) — test harness / the three run modes
- merge-supervisor — merge conflict resolution

## Planning & Research Conventions

This project keeps durable knowledge in version-controlled markdown, separate from the ephemeral beads board. The **scribe** maintains these; the orchestrator and agents read them for context.

- `.planning/progress.md` — current status + next steps. Update at the end of meaningful work.
- `.planning/roadmap.md` — high-level vision & milestones (also the output target of `vision-session`).
- `.planning/decisions/` — one ADR per file, `YYYY-MM-DD-short-title.md`, indexed in `INDEX.md`. Format: Context / Decision / Rationale / Alternatives / Consequences.
- `.research/findings/` — one research finding per file, `YYYY-MM-DD-topic.md`, indexed in `INDEX.md`. Keep research separate from the decisions it informs.
- Rule of thumb: **research** goes in `.research/`, **decisions** based on it go in `.planning/decisions/`, **status** in `progress.md`. Update the relevant `INDEX.md` whenever you add a file. Don't delete superseded entries — mark them Deprecated/Superseded.

## Project-Specific Operational Notes

### ESP32 / ESP32-S3 build
- Source the ESP environment before building on-target: `. $HOME/export-esp.sh`
- If C-compilation errors occur: `CRATE_CC_NO_DEFAULTS=1 cargo run`
- Current hardware: Adafruit HUZZAH32 + 128x32 SSD1306 OLED (being migrated to the Lilygo T-Embed: ESP32-S3, 320x170 ST7789 color, rotary encoder). See README.md for setup.

### Desktop emulator management
- Run: `cargo run --bin desktop` (includes an HTTP server on port 8080).
- **CRITICAL: never `pkill -f "desktop"`** — it can kill Docker Desktop and other processes.
- Stop it safely (in order of preference): (1) HTTP shutdown `curl -X POST http://127.0.0.1:8080/api/shutdown`; (2) close the window; (3) `pgrep -f "target.*debug.*desktop"` then `kill <PID>`; (4) `lsof -ti:8080 | xargs kill`.
- Credentials persist to `./data/credentials.json` (project dir, not home).

### Three run modes (testability)
The device must be exercisable by agents in three modes — **headless** (no window; AI drives it and inspects via captured screenshots), **windowed** (minifb, for humans without hardware), and **real target** (T-Embed). Tess owns this; see the decision in `.planning/decisions/`.

### Environment & workflow gotchas (learned)

- **Editing docs on `main` is partly broken — the two gate hooks disagree, and `.planning/**` / `.research/**` edits are unreliable.** Two PreToolUse hooks gate every Edit/Write and a deny from EITHER blocks the call, but their allowlists differ:
  - `enforce-branch-before-edit.sh` allows on main: `CLAUDE.md`, `.planning/**`, `.research/**`, memory, `.worktrees/**`, `.claude/plans/**`; denies all other code writes on main.
  - `block-orchestrator-tools.sh` allows on main only: `CLAUDE.md`/`CLAUDE.local.md`, `git-issues.md`, memory, `.worktrees/**`, `.claude/plans/**` — it does **NOT** allowlist `.planning/**` or `.research/**`. It tries to give subagents full access by detecting them (grep of `agent-*.jsonl` for the tool-use id), but that detection is **racy**, so a subagent (e.g. scribe) is intermittently misclassified as the orchestrator.
  - **Net bug (confirmed 2026-08-18):** editing an EXISTING `.planning/**` or `.research/**` doc on main fails whenever the subagent-detection misfires — even creating a NEW file there can succeed while an Edit of an existing one is denied in the same agent, because the race lands differently per call. The deny surfaces as "Cannot edit files on main branch… git checkout -b…". `CLAUDE.md` and memory ARE reliably editable on main by the orchestrator (both hooks allowlist them explicitly) — the old "orchestrator cannot Edit/Write on main" claim was too broad.
  - **Workaround:** make `.planning/**` / `.research/**` edits inside a worktree/feature branch (the `/.worktrees/` path is reliably allowed by both hooks) and merge — or fold the doc change into the relevant bead's worktree (e.g. an ADR's INDEX.md row rides in with the feature). Don't rely on direct edits to `.planning`/`.research` on main.
  - **Fixing the hooks** (align `block-orchestrator-tools.sh`'s allowlist with `enforce-branch`'s, or harden the subagent detection) is a hook edit → hand to Andreas; the auto-mode classifier blocks permission-related hook edits even with approval.
- **The auto-mode classifier blocks permission-escalating edits** (editing hooks, settings.json, or .cargo config that grants permissions) EVEN with user pre-approval. Hand those changes to the user; don't retry.
- **Build invocation (until bead ai-bitwarden-hw-key-7h7 fixes it):** the workspace default target is `xtensa-esp32s3-espidf`, so plain `cargo build/test` at the repo root FAILS. Host: `cargo <cmd> -p emulator -p bhk-core --target aarch64-apple-darwin`. Firmware: `. $HOME/export-esp.sh && cargo build -p firmware`.
- **Firmware xtensa build artifact path is SHARED across `--features` combos** (learned WS3b, 2026-08-18). Building `firmware` with a different feature set (e.g. `demo-seed` or `usb-link-echo` for a warnings check) SILENTLY OVERWRITES the single binary at the shared target path — so the binary you then flash may not be the combo you intended. Before flashing a specific build, rebuild the intended feature combo immediately beforehand, or verify the binary is the right one (e.g. `strings <binary> | grep "Entering main loop"` or another combo-specific marker).
- **Composite USB is the default firmware build (`usb-otg`, qqo.30).**
  - Flash with `devctl flash <elf>` from the workspace root. `cargo run` / plain `espflash` cannot reset a composite device (`303a:4005`); `devctl` asks the app to reboot into download mode, clears the force-download bit and flashes.
  - Safe mode (USB stays on USB-Serial-JTAG `303a:1001`, NFC off): 3 crashes in a row, no USB configuration 15 s after a bus reset, serial RX thread stalled 30 s, TinyUSB task stalled 45 s, `devctl reboot safe`, or `stty -f <cu port> 1200` (needs neither device-link nor the RX thread). `devctl reboot normal` or RESET leaves it.
  - If `devctl` gets no reply, try the 1200-baud touch. Not covered: a host that never resets the bus, or a TinyUSB control pipe too broken to take the touch. Those need BOOT+RESET (hold encoder, tap RESET, release), then `devctl flash`.
  - For unattended runs with untrusted changes add `--features usb-otg-deadman` (safe mode if no device-link frame for 60 s after boot, 10 min later).
  - Without composite USB: `cargo build -p firmware --no-default-features --features std,esp-idf-svc/native,esp-idf-svc/experimental`.
- **T-Embed CC1101 flash / boot / reset gotchas (learned 2026-08-18; the USB-Serial-JTAG points apply to safe mode, ROM download mode and builds without `usb-otg`):**
  - **GPIO0 is BOTH the BOOT strap AND the rotary-encoder button.** If the encoder button is pressed/held at reset, the chip boots into ROM download mode (`boot:0x0 (DOWNLOAD)`, "waiting for download") and never runs the app. Keep the encoder button unpressed at reset.
  - **Over USB-Serial-JTAG (no real USB-UART DTR/RTS bridge), espflash's post-flash auto-reset often lands back in download mode** instead of launching the app. The flash still SUCCEEDED ("Flashing has completed!"); the chip just needs a manual boot: tap the physical **RESET** (with GPIO0 high). Don't misread this as a failed flash or an app crash.
  - **The board has an on-board battery**, so unplugging USB does NOT power-cycle it. Recover a wedged/looping board with the **RESET button**, not a USB unplug.
  - A buggy firmware (e.g. the deferred remote-verify capture path, bead `ai-bitwarden-hw-key-zmu`) can crash the device into a reboot-loop that also blocks espflash auto-reset, needing a manual BOOT+RESET into download mode to reflash — i.e. a bad build can soft-brick the running app until reflashed. Keep hardware-risky paths off-by-default and fail-safe.
- **Windowed-mode visual verification via screencapture:** on this Mac the terminal running Claude Code has macOS Screen Recording permission, and BOTH the orchestrator AND subagents (e.g. the tester) can run `screencapture -x <file>.png` to grab the live minifb emulator window and inspect it. Do NOT assume windowed rendering is un-verifiable by agents — it is verifiable. (This is how the W7 blank-window bug should have been caught.)
- **Rendering-change verification discipline:** "tests pass + a 1x PNG + the binary launches" is INSUFFICIENT. Inspect framebuffers/PNGs at ZOOM (sub-pixel / text-overflow bugs) and, for windowed mode, screencapture the LIVE window. Evidence: W3 (sub-row text overflow) and W7/c2f (blank window) both passed weak checks and were caught only by zoomed/live inspection.
- **Beads/worktree hygiene:** `git branch -d` may balk on a merged bead branch — verify `git log main..<branch>` is empty, then `git branch -D`; when dispatching a supervisor, tell it to create its worktree from local `main` and verify the base commit (a supervisor once branched off a stale feature branch); never put backticks in a `bd -d "..."` description (the shell command-substitutes them). **`bd list` stops at 50 results by default** (a truncated list once hid a real open bead, 2026-08-19) — for audit sweeps use `bd list --limit 0` (add `--all` to include closed).
- **If `bd` misbehaves:** there is no beads daemon or SQLite database any more, so old recovery steps (`--no-daemon`, `sync --import-only`, deleting `bd.sock`) no longer apply. Start with `bd where` and `bd dolt status`. `bd sync` exit code 2 is a merge conflict to resolve by hand. **Never delete `.beads/` to "reset":** changes not yet synced exist only there. Do not game the Stop-hook's bead checks when `bd` fails — report the failure.
- **sdkconfig.defaults must live at Cargo workspace root.** esp-idf-sys resolves sdkconfig.defaults relative to CARGO_WORKSPACE_ROOT at build time, not the firmware crate directory. After the workspace split, the firmware/sdkconfig.defaults path was silently dead (no error, just ignored). Symptom: config changes (e.g., stack size) had no effect. Fix: move sdkconfig.defaults to the workspace root.
- **CRITICAL sdkconfig incremental-reconfigure trap (confirmed 2026-08-18, bead 17r).** Even with `sdkconfig.defaults` correct at the workspace root, esp-idf-sys does NOT reliably re-run its CMake reconfigure when the CONTENT of `sdkconfig.defaults` changes on an already-populated `target/` — an incremental build keeps the STALE generated `sdkconfig.h`, so the config change silently doesn't apply. This bit us hard: the main checkout's `target/` had `CONFIG_ESP_MAIN_TASK_STACK_SIZE 3584` baked in while `sdkconfig.defaults` said `32768`, giving a **3.5 KB main-task stack** that overflowed in the u8g2 render path on a vigorous encoder spin (crash + reboot). The bead 1k8 detail-view stack fix was effectively ABSENT in main-checkout builds — it only "worked" in fresh supervisor worktrees that rebuilt esp-idf-sys from scratch. **Before flashing hardware, force a genuine reconfigure and VERIFY:** `cargo clean -p esp-idf-sys && . $HOME/export-esp.sh && cargo build -p firmware`, then confirm `target/xtensa-esp32s3-espidf/debug/build/esp-idf-sys-*/out/build/config/sdkconfig.h` shows the intended value (`CONFIG_ESP_MAIN_TASK_STACK_SIZE 32768`), not the stale one. Do NOT trust that a flashed binary honors `sdkconfig.defaults` just because the file is correct.
- **T-Embed CC1101 variant display pinmap differs from plain T-Embed.** Not just the rotary encoder (GPIO4/5 vs different pins), but also the display: SPI SCLK GPIO11, MOSI GPIO9, CS GPIO41, DC GPIO16, backlight GPIO21 (plain code drove GPIO15, which is panel POWER-ENABLE on CC1101, leaving the backlight dark). Always verify pinouts for hardware variants.
- **mipidsi display_size must be the panel's native unrotated size.** Passing the logical rotated size (e.g., 320x170 for a 170x320 native panel) can exceed the framebuffer and cause InvalidDisplaySize boot-loops. Use native dimensions in display_size; apply Rotation separately.
- **Fresh-worktree esp-idf builds re-download the toolchain and can fail on sandbox SSL (learned 2026-08-18, gty.8).** Each git worktree gets its OWN `.embuild/` by default, so a worktree's `cargo clean -p esp-idf-sys` (needed to honor sdkconfig changes) triggers a full ESP-IDF re-clone + python-env reinstall, which failed here on `SSL: CERTIFICATE_VERIFY_FAILED` downloading `espidf.constraints.*` even though the MAIN checkout's `.embuild` was fully populated. Workarounds: (a) symlink the worktree's `.embuild` to the main checkout's (`ln -s <main>/.embuild <worktree>/.embuild` — both gitignored, safe to share), or (b) do the authoritative reconfigure-build in the MAIN checkout (its toolchain works; `cargo clean -p esp-idf-sys && . $HOME/export-esp.sh && cargo build -p firmware`). Verify-in-main is the reliable path when a supervisor's worktree can't reconfigure; the supervisor makes the source/config change, the orchestrator verifies the build in main.
- **Custom partition table wiring for esp-idf-sys (learned 2026-08-18, gty.8).** `CONFIG_PARTITION_TABLE_CUSTOM_FILENAME` in `sdkconfig.defaults` does NOT resolve relative to the Cargo workspace root (unlike `sdkconfig.defaults` itself). ESP-IDF's cmake (`components/partition_table/project_include.cmake`) resolves it relative to the ephemeral esp-idf-sys build-script cmake project dir under `target/.../esp-idf-sys-<hash>/out/`, so a bare `partitions.csv` at the workspace root is never found (`ninja: error: ... out/partitions.csv missing`). Correct mechanism: esp-idf-sys's `ESP_IDF_GLOB_<name>_BASE` + `ESP_IDF_GLOB_<name>_<pat>` env-var glob-copy in `.cargo/config.toml` (with Cargo's `relative = true` so no machine-specific abs path is committed) copies the CSV into that project dir. Also set `CONFIG_ESPTOOLPY_FLASHSIZE_16MB` — `gen_esp32part.py` checks table-fits-flash-size at BUILD time, not just flash time. Working example lives at `partitions.csv` + `.cargo/config.toml` on main.
- **espflash's partition-table parser PANICS on custom/non-standard partition subtypes — this BRICKED a flash (learned 2026-08-19, epic 46o).** A `vault` data partition declared with the custom subtype `0x40` made `espflash flash --partition-table` panic with `called Option::unwrap() on a None value` at `esp-idf-part-0.4.1/src/partition/mod.rs:171` — for BOTH the generated `.bin` AND the source `.csv`. It aborted mid-flash AFTER resetting the chip, leaving the board **blank/unbootable**. Note: ESP-IDF's own `gen_esp32part.py` accepts `0x40` fine (it generated the table); only espflash's separate Rust `esp-idf-part` parser is stricter and unwraps a subtype-name lookup. **Fix: use a STANDARD data subtype espflash recognizes** (we used `spiffs`/0x82). Since `VaultBlobStorage` finds the partition by **LABEL** (`esp_partition_find` by label, not subtype), the subtype tag is cosmetic — `spiffs` is a benign standard tag, no filesystem is mounted. **`esptool.py` is NOT installed in this env (only `espflash`)**, so there is no raw-write fallback that bypasses the parser — the subtype MUST satisfy espflash. Recovery from the blank board: BOOT+RESET into download mode (hold encoder/GPIO0, tap RESET, **release**), reflash; then (post-flash auto-reset lands back in download mode over USB-Serial-JTAG) tap RESET with GPIO0 high to boot the app.
- **Don't bundle multiple bead IDs into ONE supervisor dispatch (learned 2026-08-19).** Dispatching a single agent for "46o.2 + 46o.3" tripped the per-bead-worktree Stop-hook (it expects a worktree named per the bead), and the supervisor worked around it by symlinking the expected paths — a hook-gaming smell that buried the real (good) report behind a confusing "made symlinks so verification passes" final message. One bead per dispatch; if two are truly coupled, still give the agent one bead ID and note the other rides with it.

- **PN532 NFC on the T-Embed CC1101 (learned 2026-12-20, M3 spike qqo.8).** I2C0 SDA 8, SCL 18, address 0x24, RST 45, IRQ 17. **The antenna is on the SIDE of the board**, not the end face opposite USB-C that LilyGo's `docs/nfc_test.md` names; a card or phone anywhere else reads as "nothing there". The PN532's own ISO14443-4 emulation advertises FWI 9 (154 ms) and never asks for more time, leaving about 100 ms per command: do ISO-DEP in software instead (SetParameters without 0x20, `TgGetInitiatorCommand`/`TgResponseToInitiator`), which was measured at 600 ms OK / 900 ms dropped with Android's FIDO client. The ATS then has a 5 ms deadline: 400 kHz I2C, high-priority thread, ~4 ms achieved and some activations still fail. A phone that fails NFC-A activation may latch on to the PN532's FeliCa response until NFC is restarted or the key is moved away.

## Current State

- **2026-12-21 (power, battery, PIN cache, Bluetooth switch):** merged and flashed (default+`nfc`, 791 host tests). Battery indicator from voltage (the BQ27220 is set up for the wrong capacity); charge current capped at 512 mA (the chip default was 2048 mA, keep the cap). Screen-off draw 101 -> 59 mA; deep sleep after 10 min on battery with no BLE link, button wake verified by timer-less test (`reset_reason=deepsleep`). A sleeping key is not on USB: press a button before `devctl flash`. PIN cache Off/1/5/10/15/30 min (survives screen sleep, ends at deep sleep; open window = extra button starts NFC mode without PIN). Settings has a Bluetooth switch, default on; make it default off once USB typing (`z6u`) works. The built firmware file is `target/xtensa-esp32s3-espidf/debug/esp32`. Not verified on hardware: live Bluetooth off/on, BLE typing and an NFC tap on this build, PIN cache behaviour. Open: `102` (username-less NFC sign-in on Android).

- **2026-12-20 (M3 FIDO2, epic `qqo`):** USB FIDO PROVEN on hardware: harness 18/18 over USB with the `fido-test-approve` build (9 skipped), register + sign-in in Mac Chrome work. Vault passkeys are read-only on the device. Composite USB (CDC + FIDO HID) is the default build with safe mode (3 crashes, stuck USB/serial task, 1200-baud touch, `devctl reboot safe`). NFC mode: extra button (GPIO6) on the home menu -> PIN -> 60 s -> one tap, no confirmation; the extra button is Back elsewhere. Two-tap was removed: removing the phone to press the device ends the Android request, and GMS never retries on 0x27/0x2F. NFC mode works on a second Android phone; the first phone's Google Play services never closes the "Remove your key" sheet. PIN wheel stays on the last digit (qqo.51): counting detents recovers a 4-7 digit PIN, accepted, hardening in `oyd`. `nfc` is NOT a default feature yet (`qqo.35` waits for the user's NFC mode test; build 4b6be3c+nfc+usb-otg is flashed, UNVERIFIED by test). Open: `qqo.31` (Chrome username-less/deny/timeout), `.34`, `.36`, `.38`, `f8w` (devctl flash can leave the chip in download mode: `espflash board-info --before usb-reset --after watchdog-reset`), `oyd`, `z6u` (USB HID keyboard). After C shim changes run `cargo clean -p esp-idf-sys`. Runbook: `docs/fido-hardware-runbook.md`.
<!--
ORCHESTRATOR: Update this section as the project evolves.
Keep it concise — pointers to files are better than duplicated content.
-->
- **2026-08-19 (M2.5 durability tranche — host-side done, partly HW-verified):** Merged to main: deep-sleep MECHANISM (`194`, `DEEP_SLEEP_ARMED=false` — built but off, pending vault persistence + a hardware sleep/wake check); vault PERSISTENCE across reboot (`dh9` + epic `46o`: dedicated **2MB `vault` raw partition** + `VaultBlobStorage` via `esp_idf_svc` EspPartition + host-tested `vault-blob-framing` crate; **HW-VERIFIED — a credential survives reboot and reloads from the partition**); per-frame full-vault-clone RENDER fix (`3fh` — list render now scales with visible rows, not vault size); Settings SCREEN (`gty.15` — "Screen sleep" toggle + "Clear all items" confirm; HW-confirmed working). Storage decision (Andreas): PLAINTEXT for now (HW-encrypted NVS doesn't help — physical access = autofill anyway); PIN-encryption is the real future boundary (`vpq`). FLASHING GOTCHA FIXED: vault partition subtype `0x40`→`spiffs` (espflash's parser panics on custom subtypes — bricked a flash; see env-gotchas). REMAINING (batched hardware session w/ Andreas): arm deep sleep + verify sleep/wake; `gty.10` pairing/bonding + on-screen passkey + bond-survives-reboot + `nimble`→`Bitwarden Key` GAP name; optional real hundreds-of-items vault test; `clear-all`-vs-active-companion-resync gap (`pti`). Then M3 passkeys/CTAP2 (design note: NO silent auto-approve — per-auth user-presence confirm shown on-screen is the anti-phishing point).
- **2026-08-19 (M2 core PROVEN ON HARDWARE + autofill):** BLE HID typing works end-to-end on the physical T-Embed CC1101 — a credential typed over BLE into a real Mac. Merged: `gty.9` (real `BLEHIDDevice` actuator + typing worker; **PSRAM enabled** — octal 8MB — to fix a heap-OOM reboot-loop, routing the 108KB framebuffer to PSRAM while pinning the DMA scratch buffer internal; custom 3M partition), `gty.13` (detail-page redesign: default-focused **Autofill** button typing username→Tab→password as one atomic `OutputRequestBody::Sequence`, no auto-submit; restyled chip-less action menu; new `core/src/render/menu.rs`). Autofill verified on hardware. Known/parked: GAP name shows "nimble" (fix in `gty.10`), US-keyboard-layout-only (`gty.14` parked, layout-selection is the future path), agent inject-nav automation (didn't drive typing; manual works). **Remaining M2:** `gty.10` (pairing/bonding + LTK persistence + persist paired-device set + mark-active + name fix), `gty.11` (cross-platform "type into a real login form" acceptance), `gty.12` (P3 verify echo). **Next tranche (Andreas 2026-08-19, ordered):** (1) deep sleep `ai-bitwarden-hw-key-194` (enable/disable via screensaver toggle, auto-disable on USB, couples with screensaver epic `dje`) — Ada designing; (2) BT paired-device persistence = `gty.10`; (3) vault-item persistence + Settings "clear all" `ai-bitwarden-hw-key-dh9` — **security decision pending** (decrypted creds at rest changes the RAM-only trust model; lean toward HW-encrypted NVS); then (4) M3 passkeys/CTAP2.
- **2026-08-18 (M2 host-side landed):** M2 (Type it) — epic `ai-bitwarden-hw-key-gty` (BLE HID keyboard output). **All host-side + firmware-build-config work COMPLETE and merged**; typing a credential is provably working end-to-end in the emulator with NO hardware (headless test `gty.6` asserts exact typed string over `GET /api/typed`). Merged: ADR `2026-08-18-m2-ble-hid-output-seam` + roadmap rescope (basic pairing/bonding is M2, only hardening is M4); `hid-keymap` crate (US-ASCII→HID, host-tested); core `KeyboardOutput` 5th `Platform` capability + `Action::Emit` + `App::take_output` + run-loop drain (firmware `UnavailableKeyboard` stub); detail-view action menu (Reveal default-focused + Type rows, retires password press=reveal); emulator capturing sink + `/api/typed`; BLE chrome glyph + Type-row connection gating; custom 3M partition table + NimBLE sdkconfig (firmware builds BLE-ready, config-only). Spike `gty.3` confirmed `esp32-nimble` builds/links on xtensa (no TinyUSB-style blocker) but needs the custom partition (product+NimBLE overruns the stock 1MB app partition). **REMAINING — all hardware-gated, need a board session:** `gty.9` firmware BLE actuator (real `BLEHIDDevice` + typing worker), `gty.10` pairing/bonding + on-screen passkey, `gty.11` cross-platform "type into a real login form" acceptance, `gty.12` (P3) optional serial verify-echo; plus the deferred bond-persistence-across-reboot check. See epic `gty` comments.
- **2026-08-18:** M1.5 Phase 2 COMPLETE — on-hardware acceptance PASSED. Full WS6b acceptance ceremony run on the physical T-Embed CC1101 (orchestrator + Andreas): flash → ping/Pong → sync-smoke SyncAck → real Bitwarden vault synced via web-companion over real USB-serial (list + detail + masked/revealed password all rendered) → all four NavIntents injected over serial and visually confirmed → framebuffer-request safety-check fail-safe (device stayed alive). No `cts` heap crash on the realistic real-vault sync. Epic `ai-bitwarden-hw-key-2ox` closed; `2ox.6` closed. Runbook at `docs/ws6b-hardware-acceptance-runbook.md`. Follow-up `ai-bitwarden-hw-key-7ta` filed: web-companion device dropdown lists two serial nodes (data + debug-console) per board, should filter/label. Next: M2 (Type it) — note BLE HID recommended over TinyUSB/eFuse per ADR-1. See `.planning/progress.md`.
- **2026-08-17:** M0 (Platform Migration) COMPLETE. Physical T-Embed CC1101 board brought up on real hardware. All display, encoder, stack management, and feature work merged to main (merge commit ef3daf6). Epic `ai-bitwarden-hw-key-8d7` closed. M1.5 Phase 2 (device transport, overlaps M2) now unblocked. See `.planning/progress.md` for detailed M0 closure notes.
- **2026-08-11:** Migrated to a beads + multi-agent workflow (this file) and defined the 7-role team. M0 on-hardware validation work tracked in epic `ai-bitwarden-hw-key-8d7`.
- Prior product state: Phase 1.3 (credential list view w/ marquee scrolling done; detail view next) — see `.planning/progress.md`. Note `roadmap.md` status markers lag `progress.md` on completed Foundation items.

