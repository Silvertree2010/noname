<div align="center">

<pre>
   ____  ____  ____  ____ _____ ___  ___
  / __ \/ __ \/ __ \/ __ `/ __ `__ \/ _ \
 / / / / /_/ / / / / /_/ / / / / / /  __/
/_/ /_/\____/_/ /_/\__,_/_/ /_/ /_/\___/
</pre>

**A quiet terminal UI for Claude Code, written in Rust**

[![Rust](https://img.shields.io/badge/rust-2024-b497ff?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
[![Claude Code](https://img.shields.io/badge/engine-Claude%20Code-d0a9ff?style=flat-square)](https://claude.com/claude-code)
[![kitty](https://img.shields.io/badge/terminal-kitty-a6e3a1?style=flat-square)](https://sw.kovidgoyal.net/kitty)
[![license](https://img.shields.io/badge/license-AGPL--3.0-f38ba8?style=flat-square)](LICENSE)

<picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/noname-tools/noname/main/assets/demo-dark.gif"><source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/noname-tools/noname/main/assets/demo-light.gif"><img src="https://raw.githubusercontent.com/noname-tools/noname/main/assets/demo-dark.gif" width="860" alt="noname terminal UI for Claude Code: streaming answers, tool calls and an animated starfield background"></picture>

</div>

---

## About

noname is a terminal UI (TUI) for [Claude Code](https://claude.com/claude-code), built in Rust with ratatui. It replaces the interface of Claude Code, not the engine. `claude` runs underneath, so your subscription, plugins, skills, MCP servers and hooks keep working. Made for kitty with a transparent background, works in any terminal: true colour where the terminal has it, the 256 or 16 colour palette where not (Terminal.app, tmux, the Linux console), and plain stand-ins for symbols that basic fonts lack. Override with `NONAME_COLOR=truecolor|256|16` and `NONAME_ASCII=1|0`.

- streaming text, thinking and tools, diffs that write themselves in
- inline permissions and questions, rewind with `esc esc`, `/btw` side questions
- live context and limit bars, cost under every answer
- themes (default, dracula, tokyo-night, catppuccin mocha, sunflower, or your own), animated backgrounds, self updates
- image paste, `@` file mentions, background shells and subagents, `/diff`, `/mcp`, `/resume`
- Linux, macOS and Windows; optional Codex engine with `--codex`, opencode engine with `--opencode` and Antigravity engine with `--agy`

## Install

```sh
curl -fsSL https://github.com/noname-tools/noname/releases/latest/download/install.sh | sh
```
```powershell
irm https://github.com/noname-tools/noname/releases/latest/download/install.ps1 | iex
```

Also: Homebrew (`brew tap noname-tools/noname && brew trust noname-tools/noname && brew install noname`), [Scoop](https://github.com/noname-tools/scoop-noname), `.deb` and `.rpm` from the [releases](https://github.com/noname-tools/noname/releases/latest), or `cargo install noname`. AUR is coming. Needs a logged-in [Claude Code](https://claude.com/claude-code).

Docker (Claude Code is installed into the volume with Anthropic's installer on first start, then you sign in once):

```sh
docker run -it --rm -v noname-home:/root -v "$PWD":/work ghcr.io/noname-tools/noname
```

### Release channels

`0.4.0`, `0.5.0` and every other `0.MINOR.0` release is **stable**. Releases in between, like `0.3.21`, are **nightly** builds from `main`. The install scripts, Homebrew, Scoop, crates.io and the Docker `latest` tag ship stable releases only. Nightlies are GitHub pre-releases and the Docker `nightly` tag.

noname updates itself. Pick the track in `/noname` → **updates**: `stable` (default), `nightly` or `off`. Details are in [CONTRIBUTING.md](CONTRIBUTING.md#releases-and-versions).

## Usage

```sh
noname              # new session
noname -c           # continue the latest session
noname -r <id>      # resume a session
noname --codex      # use Codex as the engine
noname --opencode   # use opencode as the engine (one `opencode run` per message)
noname --agy        # use the Antigravity CLI as the engine (one `agy -p` per message)
noname code [path]  # only the code view, no chat
```

With `--opencode` the `/` menu also lists opencode's own commands `/models` (`/models provider/model` switches), `/sessions`, `/agents`, `/mcps` and `/stats`, plus its custom commands and skills.

The other engines run one process per message. They cannot ask for permission, so allow trusted commands in their own config or use auto / bypass mode. Debug any engine with `NONAME_ENGINE_LOG=/tmp/events.log`.

Other flags go straight to `claude`.

| key | | command | |
|---|---|---|---|
| `enter` | send | `/noname` | settings |
| `shift+enter`, `ctrl+j`, `\` + `enter` | new line | `/theme` | color theme |
| `esc` | stop | `/background` | animated background |
| `esc esc` | rewind | `/default-permission` | starting mode |
| `shift+tab` | cycle mode (manual, accept edits, plan, auto) | `/resume` | older sessions |
| `ctrl+o` | details | `/btw` | side question |
| `→` | accept suggestion | `/model` | cycle models |
| `ctrl+v`, `alt+v` | paste image | `/stats` | usage and stats tabs (`r` date range, `v` view) |
| `ctrl+backspace` | delete word | `/tasks` | background tasks |
| `ctrl+g` | edit in $EDITOR | `/mcp` | mcp servers |
| `ctrl+b` | move to background | `/diff` | workspace diff |
| `@` | mention a file | `/effort` | effort level |
| `↓` | tasks | `/rename` | name the session |
| `drag` | select and copy | `double / triple click` | copy word / line |
| `ctrl+z` / `ctrl+y` | undo / redo input | `/copy` | copy last answer |
| `ctrl+f` | find in chat | `/copy code` | copy last code block |
| `alt+↑` / `alt+↓` | jump between prompts | `/voice` | dictate (see below) |
| `ctrl+o` on a paste | unfold pasted text | `/rc` | remote control from claude.ai or the app |
| `ctrl+e` | code view | `/code` | code view |

Every Claude Code command and skill works as usual, except Claude Code's own `/voice`, which only works in its interactive screen; noname has its own.

### Code view

`ctrl+e` (or `/code`) puts a code editor over the chat: a file tree, tabs, syntax highlighting, find, go to line, undo and the usual shortcuts. The chat keeps running behind it, and `ctrl+e` brings it back. When the agent changes an open file, the view reloads it and marks the changed lines; if you have unsaved edits it asks first. Select some code and press `ctrl+l` to send it to the chat. `f1` lists every key. `noname code [path]` opens the editor on its own.

The gutter shows git changes against `HEAD`, and the status line shows the branch. When a language server is installed (rust-analyzer, clangd, gopls, pyright, typescript-language-server and a few others), errors and warnings are underlined, completions pop up while you type (`ctrl+space` asks for them), `f12` jumps to a definition and `ctrl+o` jumps back, and `f8` goes to the next problem. `ctrl+t` searches text in all files (ripgrep, or `git grep` without it).

Language servers can run a project's code (rust-analyzer runs build scripts and follows the project's toolchain and cargo config, pyright and pylsp run its Python, typescript-language-server loads its tsserver), so they only start once you trust the folder with `ctrl+k` (press it again to stop trusting it). Trusted folders are kept in `trusted` in the config folder. clangd only reads files and starts everywhere.

`f2` switches to vim keys: normal, insert and visual modes (`v`, `V`), motions with counts (`hjkl w b e 0 ^ $ gg G f t`), operators (`d c y > <` with a motion or doubled), `x r J p P u ctrl+r`, `/` with `n N`, and `:w :q :wq :q! :qa :e!` or `:<line>`. Open tabs, cursors, open folders and the vim setting are saved per folder and come back the next time.

### Extras

- `/voice whisper|parakeet`: local dictation, model downloaded once (Linux only for now). Build with `--no-default-features` to leave it out.
- `/phone`: text dropped as `.txt` into `~/.cache/slashphone/text/` lands in the input box.
- `/noname` → **session files on /clear**: keep, move or delete Claude Code's session files on `/clear`.

### Custom themes

Drop a `<name>.theme` into `~/.config/noname/themes/` (`%APPDATA%\noname\themes\` on Windows). Missing keys fall back to the default.

```ini
desc    = black, steel, red
fg      = #ececec
bright  = #ffffff
muted   = #b4b4b4
faint   = #7a7a7a
accent  = #e0362b
accent2 = #c9ccd1
soft    = #d6d9de
cyan    = #9aa7b4
green   = #a9c4b0
red     = #ff6b5e
pink    = #d08a8a
base    = #0a0a0a
```

## Contributing

Pull requests are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md) first; coding agents follow [AGENTS.md](AGENTS.md).

## License

[AGPL-3.0](LICENSE). noname bundles nothing; Claude Code, Codex and the background programs run from your own installation.
