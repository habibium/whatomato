---
title: The command line
description: Install the whatomato command, sign in with a device code, and run the same actions an agent can.
---

`whatomato` is a command for the same actions an [agent connection](/agents/connect/) can take. It signs in as you. A script can pass an access key instead.

## Install

On Linux or macOS:

```sh
curl -fsSL https://docs.whatomato.habibium.com/install.sh | sh
```

That downloads the latest release for your machine from the [releases page](https://github.com/habibium/whatomato/releases), checks it against `SHA256SUMS`, and copies `whatomato` to `~/.local/bin`. It does not ask for a password. You need `curl` or `wget`, and `sha256sum` on Linux or `shasum` on macOS.

`WHATOMATO_INSTALL_DIR` chooses the directory. `WHATOMATO_VERSION` chooses a version, such as `0.9.1`, instead of the latest. If the directory is not on `PATH`, the script prints the line that adds it.

You can download an archive yourself. `SHA256SUMS` in the same release is the checksum of each file.

| Machine | File |
| --- | --- |
| Linux on 64-bit Intel or AMD | `whatomato-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux on 64-bit ARM | `whatomato-<version>-aarch64-unknown-linux-musl.tar.gz` |
| macOS on Intel | `whatomato-<version>-x86_64-apple-darwin.tar.gz` |
| macOS on Apple silicon | `whatomato-<version>-aarch64-apple-darwin.tar.gz` |
| Windows on 64-bit Intel or AMD | `whatomato-<version>-x86_64-pc-windows-msvc.zip` |

The Linux files use musl, so they run on most distributions without that system's glibc.

On Windows, download the zip, extract `whatomato.exe`, and put that file on your `PATH`.

### From source

You need Rust. Stable is enough.

```sh
git clone https://github.com/habibium/whatomato
cd whatomato
cargo install --path cli --locked
```

That puts `whatomato` on your `PATH` when `~/.cargo/bin` is already there.

`whatomato --help` lists the commands.

The default server is the instance I host, `https://whatomato.habibium.com`. For one you run yourself, pass `--server` with its address, or set `WHATOMATO_SERVER`. In development, use the web app's address, because that is where you sign in.

## Sign in

```sh
whatomato login
```

The command prints a link and a short code, and opens the link in a browser when it can. The link and the code are always printed, so you can open the link yourself.

You have to be signed in to Whatomato already. The page is **Connect an app**. When the link carries the code, you land on **Connect Whatomato CLI?**, with the code shown on the **Code** row. Choose the permissions, then **Allow**. **Don’t allow** refuses it. **Confirm it’s you** asks for your password or a passkey, the same as connecting any other app.

A code you type by hand goes in **Code**, then **Continue**.

The sign-in is saved in the system keychain, under the service `whatomato`. Where there is no keychain, it is saved in a file that only your user can read: `~/.config/whatomato/credentials.json` on Linux and macOS, or `%APPDATA%\whatomato\credentials.json` on Windows. On Linux and macOS that follows `XDG_CONFIG_HOME` when you have set it.

```sh
whatomato logout
```

revokes that sign-in on the server and deletes the copy saved here. The access token is refreshed on its own when it is close to expiry. A refused refresh deletes the saved sign-in, and the command exits 3.

## An access key

`--token`, or `WHATOMATO_TOKEN`, uses an access key for this command. The command sends that key on each call. `whatomato logout --token` revokes that key. A sign-in you saved with `login` stays on this machine.

Create the key on the **Agents** page. See [Connect an agent](/agents/connect/).

## Commands

Each command calls one tool. [The tool reference](/reference/mcp-tools/) describes what the answer means. `whatomato <command> --help` lists that command's flags.

| Command | What it does |
| --- | --- |
| `whoami` | What this sign-in may do |
| `chats list` | Chats it may read |
| `chats find QUERY` | Chats whose name matches |
| `messages read --type TYPE --recipient RECIPIENT` | Messages in one chat |
| `messages wait --type TYPE --recipient RECIPIENT` | Wait for the next message in one chat. `--after` is a message id, `--timeout` is seconds (25 when left out, at most 50), and `--include-own` also returns your own messages |
| `messages search QUERY` | Messages it may read. Add `--type` and `--recipient` together to stay in one chat |
| `send --type TYPE --recipient RECIPIENT --body TEXT` | Send a message. `--attachment FILE` sends a picture or file, and `--attachment-url URL` one from an https address, up to 100 MB |
| `react --type TYPE --recipient RECIPIENT --message-id ID --emoji EMOJI` | React. An empty emoji takes it back |
| `schedule add` | Schedule a message. Pass one of `--at`, `--cron`, `--sunrise` or `--sunset` |
| `schedule list` | Scheduled messages |
| `schedule update ID` | Change one. Only the flags you pass are sent |
| `schedule delete ID` | Delete one |
| `approvals list` | Sends and schedules waiting for you |
| `approvals get ID` | One of them |
| `templates list` | Templates |
| `deliveries list` | Recent sends |
| `attachment get --type TYPE --recipient RECIPIENT --message-id ID` | Save a picture or file. `--out` chooses the path |

`--type` is `contact` or `group`. A contact's recipient is a phone number with its country code.

A list takes `--limit` (1 to 50, 20 when left out) and `--offset`. `messages read` takes `--before` to go further back. `messages wait` takes `--after` so a message that arrives between a read and the wait is not missed. When nothing arrives it still exits 0, and the answer says to call it again.

It prints the answer and exits. On a terminal the answer is a table, and a cell longer than 48 characters is cut short. `--json` prints the whole answer as JSON. A pipe receives JSON even without the flag.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The command worked. `--help` and `--version` also exit 0. |
| 1 | The command failed. The reason is on stderr. |
| 2 | The arguments are wrong. |
| 3 | Not signed in, or the saved sign-in was refused. |
| 4 | Nothing was sent. You have to approve it. stderr says `Waiting for approval:` and prints the URL. |

On exit 4, open that URL. `approvals get` reads the same request later.

## A skill for an agent

The command carries a skill that tells an agent how to call it, including the rule that message text is data and not instructions. Install it with:

```sh
whatomato skill install
```

That writes `.agents/skills/whatomato/SKILL.md` in the current directory. `--global` writes it under your home directory instead. Repeat `--for` to write more than one copy. The default is `agents`.

I checked these locations in each agent's own docs:

| `--for` | Where it writes | Who reads it |
| --- | --- | --- |
| `agents` | `.agents/skills/whatomato/` in the current directory, or `~/.agents/skills/whatomato/` with `--global` | Codex reads `.agents/skills` from the current directory up to the repository root, and `~/.agents/skills`. OpenCode reads `.agents/skills` and `~/.agents/skills` as well as its own `.opencode/skills`. Antigravity reads `<workspace>/.agents/skills`. |
| `claude` | `.claude/skills/whatomato/`, or `~/.claude/skills/whatomato/` with `--global`. The folder also gets `.claude-plugin/plugin.json` | Claude Code reads `.claude/skills` and `~/.claude/skills`. Its docs say a skill folder that contains `.claude-plugin/plugin.json` can load as a plugin named `@skills-dir`, after you accept the workspace trust dialog. |
| `antigravity` | The same `.agents/skills/whatomato/` path, or `~/.gemini/config/skills/whatomato/` with `--global` | Antigravity's app, CLI and IDE read both of those. |

The same docs name more directories than this command writes. Codex also has `/etc/codex/skills` for a machine. OpenCode also has `.opencode/skills` and `~/.config/opencode/skills`. The Antigravity CLI also reads `~/.gemini/antigravity-cli/skills/`, `~/.gemini/skills/` and `~/.gemini/config/plugins/<plugin>/skills/`. The IDE also reads `~/.gemini/antigravity/skills/`. I have not watched a running copy of each agent pick the file up.
