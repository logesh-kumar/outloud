# outloud

Claude Code, out loud. A tiny Rust `Stop` hook that reads each reply aloud
with your operating system's built-in voice. No cloud, no API keys.

| OS      | Voice used                                      |
| ------- | ----------------------------------------------- |
| macOS   | `say`                                           |
| Windows | PowerShell `System.Speech`                      |
| Linux   | `espeak-ng` if installed, otherwise `spd-say`   |

Code blocks are spoken as "code block", markdown symbols, list bullets and
table pipes are stripped, bare URLs are read as just their host name, and
replies are capped at 4000 characters. The text is passed to the voice on
stdin, never through a shell.

Only one reply is read at a time, even with several Claude Code sessions
open: a new reply from any session stops the one still being read. Closing a
session (or its terminal window) stops its voice straight away.

outloud works in Claude Code only, because it is built on Claude Code hooks.
The plugin is a thin wrapper: it needs the `outloud` binary installed
separately (see [Install](#install)). Without the binary the hooks do nothing.

## What it runs and what it touches

Everything stays on your computer. outloud makes no network requests and
sends your replies nowhere.

- **Hooks.** On `Stop` (a reply finished) and `SessionEnd` (a session
  closed), Claude Code runs `scripts/speak.sh` from the plugin, which runs the
  `outloud` binary. The script looks for it in the plugin folder, then on your
  `PATH`, then in `~/.cargo/bin`.
- **What it reads.** The reply text Claude Code passes to the hook, or, on
  older Claude Code versions, the last reply in the session's transcript file
  that the hook names. It reads nothing else.
- **What it runs.** Your OS voice: `say` on macOS, PowerShell with
  `System.Speech` on Windows, `espeak-ng` or `spd-say` on Linux. The reply is
  passed on stdin, never through a shell. It also starts a small copy of itself
  in the background that stops the voice when the Claude Code session closes.
- **Files it writes**, all in your home folder: `~/.outloud-off` (muted),
  `~/.outloud-paused` (paused), `~/.outloud-voice` (which voice process is
  speaking, so a new reply can stop it) and `~/.outloud-lock`. Nothing else is
  stored, and no reply text is saved.
- **Slash commands.** `/outloud:on`, `off`, `pause`, `resume` and `stop` run
  the matching `outloud` command and nothing else.

The binary is built from the Rust source in `src/`. Prebuilt binaries on the
Releases page are built by the `release` GitHub workflow in this repository,
with a `SHA256SUMS.txt` to check them against.

## Install

outloud is installed from this repository's own plugin marketplace. It isn't
in Anthropic's plugin directory: the directory accepts command hooks only from
Verified organizations, and outloud is a command hook.

1. **Install the `outloud` binary.** Pick one:

   - Download it from the
     [latest release](https://github.com/logesh-kumar/outloud/releases/latest):
     `aarch64-apple-darwin` for Apple Silicon Macs, `x86_64-apple-darwin` for
     Intel Macs, `x86_64-unknown-linux-gnu` for Linux,
     `x86_64-pc-windows-msvc` for Windows. Unpack it and put `outloud` (or
     `outloud.exe`) on your `PATH`. `SHA256SUMS.txt` on the release has the
     checksums.
   - Or build it with [Rust](https://rustup.rs): `cargo install outloud`

   Check it with `outloud status`. On Linux, install a voice if you have none:
   `sudo apt install espeak-ng`.

2. **Add the plugin in Claude Code:**

   ```
   /plugin marketplace add logesh-kumar/outloud
   /plugin install outloud@outloud
   ```

   The next reply is read aloud. Run `/hooks` to see the `Stop` and
   `SessionEnd` hooks if it isn't.

To update later, get the new binary the same way, then run
`/plugin marketplace update outloud` in Claude Code.

### Without the plugin

Add this to `~/.claude/settings.json`, using the binary's absolute path:

```json
{
  "hooks": {
    "Stop": [
      { "hooks": [{ "type": "command", "command": "/absolute/path/to/outloud" }] }
    ],
    "SessionEnd": [
      { "hooks": [{ "type": "command", "command": "/absolute/path/to/outloud --session-end" }] }
    ]
  }
}
```

## Try it

```sh
echo '{"transcript_path":"/path/to/transcript.jsonl"}' | outloud --dry-run
```

`--dry-run` prints the speech command and the cleaned text instead of speaking.

## Turn it on and off

With the plugin installed, use the slash commands:

```
/outloud:off
/outloud:on
```

From a terminal, the binary does the same thing:

```sh
outloud off      # mute
outloud on       # unmute
outloud toggle   # flip
outloud status   # show the current state
```

The switch is a file, `~/.outloud-off`. It takes effect on the next reply, in
every session, with no restart. `outloud off` also stops the reply being read.

## Pause, resume and stop

```
/outloud:pause
/outloud:resume
/outloud:stop
```

Or from a terminal: `outloud pause`, `outloud resume`, `outloud stop`.
Stop cuts the current reply off; the next reply is still read.

- To remove it for good: `/plugin uninstall outloud@outloud`, or delete the `Stop` and `SessionEnd` entries from your settings.
- Run `/hooks` in Claude Code to see whether the hook is registered.

## Develop

```sh
cargo test
cargo clippy --all-targets
cargo install --path .
```

## Release

Releases are run by [release-please](https://github.com/googleapis/release-please).
Write commit messages (or squash-merge PR titles) as conventional commits:
`fix: ...` for a patch release, `feat: ...` for a new feature, `feat!: ...`
for a breaking change. `chore:`, `docs:` and `ci:` don't start a release.

On each push to `main`, release-please keeps a release PR open that bumps the
version in `Cargo.toml`, `Cargo.lock` and `.claude-plugin/plugin.json`
together and updates `CHANGELOG.md`. Merging it:

1. tags `vX.Y.Z` and creates the GitHub release,
2. builds macOS, Linux and Windows binaries and attaches them with a
   `SHA256SUMS.txt`,
3. moves `stable` to the release, which publishes the plugin.

Publishing to crates.io is still by hand: `cargo publish` from the tag.

The `release` workflow can also be run by hand from the Actions tab with a
tag, to add missing binaries to an older release. It works whether or not
the release already exists.

### Publish the plugin

`stable` always points at the latest release. It is kept for a future
listing in Anthropic's plugin directory, which follows one branch (outloud
isn't listed there yet). Each release moves it. To move it by hand, run the
`publish-plugin` workflow from the Actions tab. It checks the plugin and then
moves `stable` to the commit you chose. Without Actions, do the same by hand:

```sh
claude plugin validate --strict --profile directory .
git push origin main:stable
```

## License

MIT
