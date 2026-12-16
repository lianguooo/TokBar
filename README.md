<div align="center">

<img src="src-tauri/icons/128x128@2x.png" width="100" alt="TokBar" />

# TokBar

**One dashboard for everything your AI coding agents spend.**

Tokens · Cost · Sessions · Models · Billing blocks, all parsed from local logs.
No account, no upload, fully offline.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-macOS%20%7C%20Windows-lightgrey)
![Tauri](https://img.shields.io/badge/Tauri-v2-24C8DB?logo=tauri&logoColor=white)
![React](https://img.shields.io/badge/React-19-61DAFB?logo=react&logoColor=white)

**English** · [简体中文](README.zh-CN.md)

</div>

![Overview](docs/screenshots/overview.png)

| Trends | Models |
|:---:|:---:|
| ![Trends](docs/screenshots/trends.png) | ![Models](docs/screenshots/models.png) |

<details>
<summary><b>More screenshots: Billing Blocks</b></summary>

![Billing Blocks](docs/screenshots/blocks.png)

</details>

## What is TokBar?

TokBar is a cross-platform desktop app (macOS / Windows) that analyzes how you use AI coding agents on your machine: token usage, cost, requests, sessions, model distribution, agent distribution, and historical trends.

It is not a chat client. It is the dashboard for where your tokens and money go, and it lives in the menu bar so today's spend is always one glance away.

## Features

- **Multi-agent**: Claude Code, Codex CLI and Kimi CLI out of the box, with an adapter architecture ready for more
- **API-equivalent estimates**: whole-request long-context pricing, 5m/1h cache-write pricing, cache-read discounts, fast/priority rates and missing-price warnings
- **Menu bar ticker**: today's cost or token count right next to the clock
- **5-hour activity windows**: local usage grouping with live token rates; not official subscription reset windows
- **Trends & breakdowns**: daily/weekly/monthly charts by agent, model, and token type
- **Local & private**: everything is parsed and stored locally in SQLite; nothing leaves your machine
- **Light & dark themes**, accent colors, and an English/中文 interface

## Supported data sources

TokBar supports 16 AI coding agents.

| Agent | Location | Format |
|---|---|---|
| Claude Code | `$CLAUDE_CONFIG_DIR` / `~/.config/claude/projects` / `~/.claude/projects` | JSONL |
| Codex CLI (OpenAI) | `sessions/` and `archived_sessions/` under `$CODEX_HOME` | JSONL |
| Antigravity | `~/.gemini/{antigravity,antigravity-ide,antigravity-cli}/conversations/*.db` | SQLite + Protobuf |
| Gemini CLI | `$GEMINI_DATA_DIR` or `~/.gemini/tmp` | JSON / JSONL |
| OpenCode | `$OPENCODE_DATA_DIR` or `~/.local/share/opencode` | SQLite + JSON |
| OpenClaw | `$OPENCLAW_DIR` or `~/.openclaw` | JSONL |
| GitHub Copilot CLI | `~/.copilot/otel/*.jsonl` | OTEL JSONL |
| Qwen Code | `projects/*/chats/` under `$QWEN_DATA_DIR` or `~/.qwen` | JSONL |
| Kimi CLI | `sessions/**/wire.jsonl` under `$KIMI_DATA_DIR` or `~/.kimi` | JSONL |
| Amp | `threads/` under `$AMP_DATA_DIR` or `~/.local/share/amp` | JSON |
| Droid (Factory) | `$DROID_SESSIONS_DIR` or `~/.factory/sessions` | JSON |
| Goose | `sessions.db` in the Goose data dir or `$GOOSE_PATH_ROOT` | SQLite |
| Kilo | `kilo.db` under `$KILO_DATA_DIR` or `~/.local/share/kilo` | SQLite |
| Codebuff | `~/.config/manicode*/projects` or `$CODEBUFF_DATA_DIR` | JSON |
| Hermes Agent | `state.db` under `$HERMES_HOME` or `~/.hermes` | SQLite |
| pi-agent | `$PI_AGENT_DIR` or `~/.pi/agent/sessions` | JSONL |

Sources with no local data are detected automatically and simply stay empty. Adding another agent is one file in `src-tauri/src/adapters/`.

## Install

Download the latest installer from [**Releases**](https://github.com/peng2132/TokBar/releases):

- **macOS**: `*_aarch64.dmg` (Apple Silicon) or `*_x64.dmg` (Intel)
- **Windows**: `*_x64-setup.exe` or `*.msi`

> Builds are currently unsigned. On macOS, if you see "TokBar is damaged", run `xattr -cr /Applications/TokBar.app` once. On Windows, click "More info", then "Run anyway" on the SmartScreen prompt.

## Accuracy

Parsing and billing logic is ported from [ccusage](https://github.com/ryoppippi/ccusage), an implementation validated against large amounts of real-world data:

- Full `message.usage` token schema, including `cache_creation` `ephemeral_5m/1h` breakdowns
- Deduplication by `messageId + requestId`, keeping the record with more tokens on conflict
- LiteLLM pricing (embedded offline snapshot + online refresh) with three-level model-name matching
- Cost modes: `auto` (prefer logged costUSD) / `calculate` (always recompute) / `display` (logged costUSD only)
- [Antigravity](docs/antigravity-usage.md) uses native generation records and excludes legacy Codex relays from totals. Dismiss individual or all current pricing alerts and restore them in Settings → Pricing Data.

## Development

```bash
pnpm install
pnpm tauri dev      # development mode
pnpm tauri build    # package (macOS .app/.dmg, Windows .msi/.exe)
```

End-to-end backend test (scans real local data):

```bash
cd src-tauri && cargo test --test pipeline -- --nocapture
```

### Architecture

```
src-tauri/src/
├── adapters/        # one adapter per agent data source
│   ├── claude.rs    # Claude Code JSONL parsing
│   ├── codex.rs     # Codex CLI parsing
│   └── kimi.rs      # Kimi CLI parsing
├── pricing.rs       # LiteLLM pricing + model matching
├── cost.rs          # tiered cost calculation
├── db.rs            # SQLite incremental cache (skips unchanged files)
├── aggregate.rs     # daily/sessions/models/projects/blocks aggregation
├── types.rs         # normalized UsageRecord
└── lib.rs           # Tauri commands

src/
├── pages/           # Overview / Trends / Sessions / Models / Blocks / Settings
├── components/      # shadcn-style UI + Recharts charts
└── lib/             # api.ts (typed invoke) / format.ts / i18n.tsx
```

Data flow: on launch (and every 60s) incrementally scan log directories → parse & normalize → dedupe into SQLite (priced via LiteLLM on insert) → frontend queries aggregates by time range / cost mode.

## Credits

- [ccusage](https://github.com/ryoppippi/ccusage): TokBar's parsing and billing logic is ported from this project
- [Tauri](https://tauri.app) · [LiteLLM](https://github.com/BerriAI/litellm) (pricing data) · [Recharts](https://recharts.org)
- Special thanks to the [LinuxDO](https://linux.do/) community for their recognition and support.

## License

[MIT](LICENSE)

Dollar amounts are API-equivalent estimates or reported log amounts, not subscription credits or actual spending. See [pricing verification](docs/pricing-verification.md) for sources and limits.
