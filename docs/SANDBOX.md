# The OS sandbox

Every command the model runs with `bash` runs inside the operating system's
sandbox ([`GOVERNED_CORE.md`](GOVERNED_CORE.md)):
Seatbelt on macOS, bubblewrap on Linux, a restricted token on Windows. The
workspace is writable; Zavora's stores and the harness's protected paths are
read-only; reads elsewhere and the network are denied. Commands you type
yourself (`!command` in the Workspace) are yours and run on the host.

## Per operating system

| | macOS: Seatbelt | Linux: bubblewrap | Windows: restricted token (partial) |
|---|---|---|---|
| Needs | Nothing: `sandbox-exec` is built in | `bwrap` installed and unprivileged user namespaces (Ubuntu 24.04: `sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0`) | Git for Windows `sh` on `PATH` |
| Workspace | Writable; read-only in PLAN | Writable; read-only in PLAN | Writable, labelled Low integrity (`icacls` reverts it) |
| Protected paths | Read-only; a missing top-level one cannot be created | Read-only when they exist | **Writable** |
| Reads outside the workspace | Denied, except the system runtime and your toolchains (`~/.cargo`, `~/.rustup`, pyenv, nvm, `PATH`) | Only mounted paths exist | **Not confined** |
| Network | Denied, or only the hosts you allow | Denied (`--unshare-net`), or only the hosts you allow | **Open** |
| Background processes | Killed with the command's process group | Ended with the PID namespace | Ended with the Job Object |
| Commands in BUILD | Run without asking | Run without asking once every top-level protected path exists; until then they ask ([below](#on-linux-why-commands-ask-in-a-new-project)) | Ask |

Protected paths are the harness's (`.git` hooks, config and info, `.adk`,
`.skills`, `.claude`, `.cargo`, `AGENTS.md`, `AGENT.md`, `CLAUDE.md`,
`MEMORY.md`, `.envrc`, `lefthook.yml`, `lefthook.yaml`) and Zavora's
`.zavora/`, which holds its sessions, memory, file history and project
configuration. The sandbox keeps them read-only at the workspace root.

| Root-level protected path | macOS (Seatbelt) | Linux (bubblewrap) |
|---|---|---|
| Exists | Read-only; a command that writes it is stopped (`Killed: 9`, exit 137), so `git checkout` or `tar -x` fails instead of reporting success with files missing | Read-only; the write fails with "Read-only file system" |
| Does not exist | Cannot be created; the command is stopped the same way | Can be created, so commands ask until each exists ([below](#on-linux-why-commands-ask-in-a-new-project)) |

The harness also keeps its own names read-only where they exist below the root,
four directories deep, with a plain refusal: a `git checkout` that changes a
tracked `docs/AGENTS.md` reports success and leaves the old file. That is the
harness's behaviour, which Zavora does not change.

Zavora's other configuration names — `.agents/`, `.mcp.json`, `.opencode/`,
`.gemini/`, `.grok/`, `.kiro/`, `GEMINI.md`, `AGENTS.override.md`,
`CLAUDE.local.md`, and `.zavora/` below the root — are writable by commands, at
the root and at any depth, so `git checkout`, `git pull`, `git stash pop` and
`tar -x` work on repositories that track them. What a run loads is decided
where it loads it: folder trust fingerprints every configuration file in the
working directory, the project root and every directory between them, so a file
a command adds or changes is not loaded until you trust the folder again
([`FOLDER_TRUST.md`](FOLDER_TRUST.md#what-is-recorded-and-when-zavora-asks-again)).

Zavora's stores under `~/.zavora` (configuration, folder trust, standing rules,
modes) are outside the workspace, so the sandbox cannot read or write them.
When Zavora starts in a subdirectory of a project, the workspace is that
subdirectory: the project root's own names are outside it, where neither the
file tools nor a sandboxed command can write.

The model's file tools are stricter than commands: an edit to any of Zavora's
configuration names above, at any depth of the workspace, asks every time, and
an edit inside `~/.zavora` or a `.zavora/rag/` (the search index `zavora-cli rag
ingest` writes; the model reads it only through `rag_search`) is refused. No
standing rule, mode or project configuration lifts either. An edit you approve
is not a trust decision: the next run asks before loading the changed file.

The files an edit acts on are the files the tool would write: a path is judged
as written, normalised against the working directory and through symlinks, and,
for a path starting with `~/`, also as your home directory (the tools write the
first, a shell the second; the stricter answer counts). `apply_patch`'s files
are read by the patch parser the tool itself uses, so every header it accepts
counts, however it is indented (spaces, tabs, a no-break space) or spelled
(`*** Move to:`, CRLF, a heredoc wrapper). A patch the parser cannot read is
refused before anything runs, since the files it would change cannot be known.

**Known limits, as ADK-Rust 3.0 documents them:** git runs code from a writable
`core.hooksPath`; `.env` files inside the workspace stay readable to commands;
`cargo` fails if `~/.cargo/config.toml` holds a token; on Windows, MSYS2
installations off `PATH` are not isolated and commit hooks fail.

## Why commands run without asking

In BUILD, a sandboxed command runs without a prompt, because the sandbox, not a
reading of the command, decides what it can touch: it can change the workspace
(as BUILD allows edits after asking, and the folder is under version control),
but not your protected paths, your home directory or the network. This replaces
2.1's list of read-only commands. A command still asks when:

| Situation | Why |
|---|---|
| You allowed network hosts or the whole network | An admitted host could receive the workspace |
| On Windows | The restricted token leaves protected paths writable |
| On Linux, a top-level protected path is missing | bubblewrap cannot stop a command creating it ([below](#on-linux-why-commands-ask-in-a-new-project)) |
| `[sandbox] auto_allow = false` | Your choice |
| A permission rule asks about it (`always_ask`, `require_confirm_tool`) | Ask rules ask in every mode |

### On Linux: why commands ask in a new project

Seatbelt can refuse to create a file that does not exist yet; bubblewrap can only
mount what exists. So on Linux a sandboxed command could create a protected path
the project does not have yet — an `AGENTS.md` that instructs the next session,
an `.envrc` direnv runs, a `lefthook.yml` that runs at the next commit, a
`.cargo/config.toml` cargo obeys. ADK-Rust's harness therefore runs sandboxed
commands without asking only when every top-level protected path exists; until
then each command asks, and the containment is unchanged. Zavora checks its own
protected paths the same way, before every command in BUILD and AUTO, and that
question is answered by a person only. Zavora does not create the paths for
you, because they would appear in your repository.

`/sandbox` and `zavora-cli doctor` name the missing paths and the command that
creates them, for example:

```bash
mkdir -p .adk .skills .claude .cargo .zavora && touch AGENT.md MEMORY.md .envrc lefthook.yml lefthook.yaml
```

Run it once in the project (empty files are enough; commit them or list them in
`.git/info/exclude`), and sandboxed commands run unasked from the next start.
Alternatively remember the commands you trust: `A` on the approval card, or
`/permissions allow bash:cargo test*`.

| Mode | `bash` |
|---|---|
| READ-ONLY | Refused (reads only, through the file tools) |
| PLAN | Runs in the sandbox with the workspace read-only |
| BUILD | Runs in the sandbox without asking (above) |
| AUTO | Runs in the sandbox without asking (on Windows, where protected paths stay writable, and on Linux while a top-level protected path is missing: asks) |

## When a command needs the host

A command that fails because of the sandbox (no network, a path outside the
workspace) comes back with a hint. The model may retry it once on the host,
naming the failed call and a reason. The retry has its own approval card,
marked **OUTSIDE THE SANDBOX**, which offers only `Y` and `N`: it is never
remembered, no standing rule answers it, and `--always-approve` alone does not
either. A run with nobody to ask allows it only with `--allow-unsandboxed`
together with `--always-approve` or a matching `--approve-tool bash`.
`[sandbox] allow_unsandboxed_retry = false` turns retries off.

## When no sandbox works

Without a working enforcer (bubblewrap missing on Linux, for example), the
worker has no `bash` tool at all, and Zavora prints one line saying why. It
does not fall back to running commands on the host. To use the shell anyway,
turn the sandbox off explicitly:

```bash
zavora-cli --no-sandbox chat
```

or in your own configuration:

```toml
[profiles.default.sandbox]
enabled = false
```

With the sandbox off, `bash` runs on the host with your permissions, every
command asks in BUILD and AUTO, PLAN refuses commands, and `/sandbox` says so.

## Granting more access

| Need | For this run | Always (your `~/.zavora/config.toml`) |
|---|---|---|
| Write another directory | `--add-dir ../shared` | `extra_write = ["../shared"]` |
| Read another directory | — | `extra_read = ["~/datasets"]` |
| Reach a package registry | `--allow-host pypi.org:443` | `allow = ["pypi.org:443", "*.pythonhosted.org:443"]` |
| The whole network | — | `network = true` |
| A host-only tool (Docker socket, a local server) | `--no-sandbox`, or approve a retry on the host | `enabled = false` |

```toml
[profiles.default.sandbox]
extra_write = ["../shared"]
allow = ["pypi.org:443", "*.pythonhosted.org:443"]
```

A directory granted this way is writable as a whole, its configuration names
(`.zavora/`, `.mcp.json`, `AGENTS.md`, ...) included: the sandbox guards those
names only at the workspace root. A run that later starts in that directory
loads nothing a command wrote there until you trust the folder with those files
in it
([`FOLDER_TRUST.md`](FOLDER_TRUST.md#what-is-recorded-and-when-zavora-asks-again)).

Hosts are reached through a proxy the sandbox starts for each command. `/sandbox`
in the Workspace or the classic chat, and `zavora-cli doctor`, show the enforcer,
what this session got, the network, granted paths, and the protected paths.

## What a project may change

A trusted project's `[sandbox]` in `.zavora/config.toml`, and its
`.adk/harness.toml`, may only restrict:

| Key | A project may |
|---|---|
| `enabled` | Only `true` |
| `network` | Only `false` |
| `allow` | Narrow your list, or replace an open network with a list |
| `extra_read` | Add paths inside the project; a path outside it (under `~/`, absolute, with `..`, or through a link that leads out) is ignored and named, since reading your other files is yours to grant |
| `extra_write` | Nothing |
| `auto_allow`, `allow_unsandboxed_retry` | Only `false` |
| `.adk/harness.toml` `sandbox`, `fail_if_unavailable`, `network_allow` | Turn the sandbox on, require it, narrow the network |

## Hooks

Hooks you configure in your own agents run on the host, as you wrote them.
Hooks that come from the repository (a project agent's hooks, `.adk/harness.toml`
`[[hooks]]`) run inside the sandbox, as the repository's commands do: they can
read and write the workspace and nothing else, and have no network.
