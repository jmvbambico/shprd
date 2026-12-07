# Agents

Status: design; facts below were checked on one machine on 2026-10-27.

## Supported CLIs (first release)

| CLI | Version checked | Conversation record | Provider errors recorded |
|---|---|---|---|
| Claude Code `claude` | 2.1.311 | `~/.claude/projects/<cwd-slug>/<session>.jsonl` | yes: `isApiErrorMessage: true`, `error: "rate_limit"`, text with the reset time |
| Codex `codex` | 0.164.0 | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` | yes, plus quota on every turn (below) |
| OpenCode `opencode` | 1.18.35 | `~/.local/share/opencode/opencode.db` (SQLite: `session`, `message`, `part`, `event`) | final errors in `message.data.error`; **retries are not persisted** |
| Kilo `kilo` | 7.7.3 | `~/.local/share/kilo/kilo.db` (same schema; Kilo is an OpenCode fork) | final errors in `message.data.error`; retries not persisted |
| Antigravity `agy` | 1.5.25 | not read yet: format unseen (no network to record one, SHP-298); the CLI log is `~/.gemini/antigravity-cli/log/cli-*.log` | none seen |
| Pi `pi` | 1.4.0 | `~/.pi/agent/sessions/<cwd-slug>/<ts>_<id>.jsonl` | `stopReason: "error"` plus `errorMessage`; no reset time |

The record serves two jobs:

1. **`shprd·chat`** draws the orchestrator's conversation from it.
2. **The watchdog** reads provider errors from it.

Each CLI gets a small reader. Locations and formats are kept as data in the
harness table, so supporting a new CLI version is a table change.

## Quota visibility

| CLI | Before dispatch | After failure |
|---|---|---|
| codex | yes: `event_msg/token_count.rate_limits.primary{used_percent, window_minutes, resets_at}` | yes |
| claude | yes: the OAuth usage windows `five_hour` and `seven_day` with `resets_at` | yes, with reset time |
| opencode | no (`opencode stats` is local token/cost accounting) | final error only |
| kilo | no | final error only |
| pi | no | error message only |

For CLIs that can't report quota up front, the screen-and-silence watchdog does
the work. See [Availability](availability.md).

### How quota and retries are read (verified 2026-10-27)

| CLI | Source |
|---|---|
| claude | `GET https://api.anthropic.com/api/oauth/usage`, bearer token from Claude Code's own Keychain credential; `five_hour` / `seven_day` with `utilization` or `used_percentage` and `resets_at`. |
| codex | `GET https://chatgpt.com/backend-api/wham/usage`, token and account id from `~/.codex/auth.json`; `rate_limit.primary_window` / `secondary_window`, `reset_at`, `credits`. |
| kilo | `kilo profile --json` balance; on the free router the balance doesn't bind. |
| opencode, kilo | `opencode serve` / `kilo serve`: `GET /session/status` and the `/event` SSE stream carry `SessionStatus {type: "retry", attempt, message, next}` while a turn is being retried. Also `session.next.retried` and `session.error` with `statusCode` and `isRetryable`. |
| pi | `--mode json` / `--mode rpc` emit `auto_retry_start {attempt, maxAttempts, delayMs, errorMessage}` and `auto_retry_end`. No quota. |

## Harness table

One TOML file per CLI in `data/harness/`, loaded and validated by
`shprd-agents::spec` (exposed as `shprd_agents::Harness`):

- **detect:** binary name, version arguments, sign-in hint.
- **launch:** the interactive command, plus **argument templates**:
  `model_args`, `effort_args`, `system_prompt_args`, `resume_args`,
  `auto_approve`. Each element is one argv token with at most one placeholder:
  `{model}`, `{effort}`, `{prompt}`, `{prompt_file}` or `{session}`. For example,
  Codex's effort is `["-c", "model_reasoning_effort={effort}"]`.
  `render_args` fills them in.
- **models:** the command that lists them.
- **records:** format (`jsonl` or `sqlite`) and a location pattern. The
  location may use `~` (first component only), `{cwd_slug}`, `{session}`,
  `{yyyy}`, `{mm}`, `{dd}`, and `*` within one component. For example,
  `~/.codex/sessions/{yyyy}/{mm}/{dd}/rollout-*.jsonl`.
- **quota:** source (`anthropic_oauth`, `codex_wham`, `kilo_profile` or
  `none`) and the live retry signal, if any.
- **skills:** `home_dirs` (must start with `~/`) and `project_dirs` (relative
  to the repo root, e.g. Codex's `.agents/skills`).
- **dry_patterns:** on-screen strings that mean "rate limited" or "out of
  quota".
- `launch.verified` and `records.verified` say whether those facts were
  checked on a real machine.

The starting data comes from herdr-projects' per-CLI table (MIT, credited in the
README) and is re-checked against each CLI version we support.

## Antigravity (`agy`)

Google's Antigravity CLI, installed by the `antigravity-cli` brew cask as
`/opt/homebrew/bin/agy`. Checked against 1.5.25 on 2026-12-07 with `agy --help`,
`agy models`, `agy usage` and a launch under a private `HOME`. The spec is
`data/harness/antigravity.toml`; each field there names the output it came from.

- **Vendor:** `google`, so it counts as a different vendor from `anthropic`,
  `openai` and the multi-model CLIs for cross-vendor review. Its models
  (`gemini-4-hydrogen-*`) are in the `google` family.
- **Detection:** binary `agy`, version from `agy --version`. The sign-in probe
  is `agy models`: it lists the models and exits 0 when signed in, and prints
  "Error: Please sign in to view available models." and exits 1 when not.
  Signing in is launching `agy` with no arguments.
- **Models:** `agy models` prints one `<id><TAB><display name>` per line on
  stdout (today `gemini-4-hydrogen-high`, `-xhigh`, `-medium`, `-low`). Effort
  levels are `--effort low|medium|high|xhigh|max`.
- **Launch:** `agy [--model M] [--effort E] [mode flags]`. The brief is typed
  as the first turn (no system-prompt flag). Resume is `--conversation <id>`.
  A reviewer gets `--sandbox`; full access is `--dangerously-skip-permissions`.
- **Permission modes:** `plan` (`--mode plan`, the default and the reviewer's
  mode), `accept-edits`, `auto` (`--mode accept-edits` / `--mode auto`),
  `sandbox` (`--sandbox`) and `full`. Claude's and Codex's modes map to the
  nearest of these.
- **Ready line:** `? for shortcuts`, the statusline hint of a signed-in session.
  Unverified live: the only sessions run for the check used a private, signed-out
  `HOME`, which shows the sign-in menu. The `#[ignore]` test `agy_live` settles it
  with `SHPRD_AGY_LIVE_HOME` pointing at a private home that is signed in.
- **Records (checked 2026-12-07, SHP-298):** a session's record could not be
  recorded: this machine had no network (DNS for `daily-cloudcode-pa.googleapis.com`
  failed, so `agy usage` and any model call fail) and a private `HOME` is signed
  out. What is known: `~/.gemini/antigravity-cli/conversations/` and `brain/`
  are empty, and `conversation_summaries.db` is a SQLite index (table
  `conversation_summaries` with `conversation_id`, `title`, `preview`,
  `step_count`, `status`, `workspace_uris`, a `raw_summary` blob, and an FTS5
  table holding per-conversation `user_step_byte_offsets` and
  `agent_step_byte_offsets`), so the conversation files are step streams read by
  byte offset, in a format not yet seen. No transcript reader is written, and no
  fixture is invented. Chats fall back to reading agy's screen, as for any program
  with no reader, until a signed-in session has been recorded.
- **Quota:** `Quota exhausted`, `429 Too Many Requests`, `RESOURCE_EXHAUSTED` and
  `rate_limit_exceeded` (whole phrases) dry the program from the bottom of its
  pane (test `antigravitys_quota_wording_dries_the_program`). Nothing reads
  `agy usage` yet.
- **Not covered yet:** no ask hook, no transcript reader, no `agy usage` reader.

## Launch environment

Agents are started with a clean, known environment, never the parent's as-is.
For example, a parent that sets `OPENCODE_DISABLE_EXTERNAL_SKILLS=1` would hide
every global skill from OpenCode. `shprd doctor` checks what each agent actually
sees in the environment shprd will launch it with.
