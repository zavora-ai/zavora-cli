# @zavora-ai/zavora-cli

Install the ADK-Rust 3.0 Zavora terminal agent from npm with a prebuilt binary from GitHub Releases.

The npm distribution also installs the governed `computer-use-mcp` companion.
DOCX, PowerPoint, Excel, and PDF MCP servers are linked into the Zavora binary,
so the essential artifact surface does not require separate global packages.

## Install

```bash
npm i -g @zavora-ai/zavora-cli
```

Supported platforms:
- macOS: `x64`, `arm64`
- Linux: `x64`, `arm64`

The assistant runs shell commands in the operating system's sandbox. On Linux
that is `bubblewrap`, which npm cannot install: without it the assistant has no
shell. `zavora-cli doctor` reports the sandbox and what to install.

If your platform is not supported, install from cargo:

```bash
cargo install zavora-cli
```

## Usage

```bash
zavora-cli chat
zavora-cli models
```
