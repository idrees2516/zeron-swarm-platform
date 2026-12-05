# Zeron

Control your coding agents (Claude Code, Codex, Cursor, OpenCode, Devin, Grok, Hermes, Pi, Antigravity, Muse Code, fx) locally by default, with optional multi-device sync.

*English | [简体中文](README.zh-CN.md) | [한국어](README.ko.md) | [日本語](README.ja.md) | [Español](README.es.md)*

![Zeron desktop app](docs/media/readme/app-screenshot.jpg)

## Desktop app

Download the latest release for your platform from [GitHub Releases](https://github.com/zeronsh/zeron/releases/latest):

- **macOS** (Apple silicon, macOS 13+) — `zeron-<version>-macos-arm64.dmg`
- **Windows** — `zeron-<version>-windows-x86_64-setup.exe`
- **Linux** — `zeron-<version>-linux-<arch>.tar.gz`, then run its `install.sh`

No account or network connection is needed; sessions stay on your device. The desktop app is built on [zgx](https://zgx.zeron.sh) (native Rust with a hot-reloading Luau UI supporting plugins, templates, and themes) and updates itself.

## Swarm orchestration

Zeron also runs **agent swarms** — on this device, headless, or mirrored onto [Rivet](https://rivet.dev) durable objects. Give a prompt and a main agent plans it, a coordinator dispatches one worker per step (research with live web + code search, implementation, tests, sandbox verification, review), and the results stream live into Settings → Swarm:

```bash
export OMNIROUTE_API_KEY=…      # routed model calls (optional: narrative mode needs no key)
export RIVET_ENDPOINT=…         # mirror agents onto Rivet durable objects (optional)
zeron                          # then: Settings → Swarm → start a task
```

- **Durable checkpoints**: every agent is a script plus a cursor in SQLite — pause, resume, and crash-recovery all continue where they stopped.
- **Sandbox verification**: generated code really runs — `nvx` micro-VMs, `unkernel` (Linux compiled to WebAssembly), Docker, or a plain process, auto-detected.
- **Ripgrep over online repos**: Sourcegraph's streaming search, the GitHub code search API, or a shallow clone + the ripgrep engine itself.
- **Computer use**: structural browser snapshots with refs (click/type/scroll), plus screenshots for vision grounding.
- **OmniRoute**: one OpenAI-compatible endpoint routed per policy (quality / balanced / latency / cost) with fallback chains and usage stats.

See [docs/swarm.md](docs/swarm.md) for the architecture and every environment variable.

## Headless (CLI)

For servers and other machines without a display, such as a VPS that keeps agents running after you close your laptop. Linux only:

```bash
curl -fsSL https://zeron.sh/install.sh | sh
zeron status
```

The installer starts the engine as a background service that survives reboots.

```bash
zeron status      # local/synced mode and engine status
zeron update      # update to the latest release
zeron daemon start|stop|restart|status
```

## Multi-device sync (optional)

Sign in to start an agent on one device and follow or drive it from another:

```bash
zeron daemon stop
zeron login        # or: zeron logout to return to local-only
zeron daemon start
```

Devices signed in to the same account can read and write each other's workspace files, so only sign in devices you trust. Existing local sessions are never uploaded.

## Sponsors

Thank you to [The Context Company](https://www.thecontextcompany.com/) for sponsoring Zeron. You can help fund Zeron's development too by [becoming a sponsor on GitHub](https://github.com/sponsors/zeronsh).

---

Developing or curious how it works? [Ask DeepWiki](https://deepwiki.com/zeronsh/zeron), read [ARCHITECTURE.md](ARCHITECTURE.md), or see [CONTRIBUTORS.md](CONTRIBUTORS.md) and [apps/zgx/README.md](apps/zgx/README.md).

Licensed under the [MIT License](LICENSE).
