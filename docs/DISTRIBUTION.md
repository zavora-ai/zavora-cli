# Distribution Channels

`zavora-cli` supports three installation channels:

1. Cargo: `cargo install zavora-cli`
2. npm: `npm i -g @zavora-ai/zavora-cli`
3. Homebrew: `brew install zavora-ai/tap/zavora-cli`

## Release Artifacts

Tag pushes (`vX.Y.Z`) trigger `.github/workflows/release.yml` to build and upload:

- `zavora-cli-vX.Y.Z-linux-x64.tar.gz`
- `zavora-cli-vX.Y.Z-linux-arm64.tar.gz`
- `zavora-cli-vX.Y.Z-darwin-x64.tar.gz`
- `zavora-cli-vX.Y.Z-darwin-arm64.tar.gz`
- `checksums.txt`

The npm package downloads these artifacts during `postinstall`.

## Runtime requirements

The shell the assistant runs commands in is the operating system's sandbox
([`SANDBOX.md`](SANDBOX.md)); no channel can install it for you:

| OS | Needs | Without it |
|---|---|---|
| macOS | Nothing: `sandbox-exec` is part of macOS | — |
| Linux | `bubblewrap` (`bwrap`) and unprivileged user namespaces (Ubuntu 24.04: `sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0`) | The assistant has no shell; `--no-sandbox` runs commands on the host, each asking |
| Windows | Git for Windows, with its `bin` folder (`sh`) on `PATH` | The assistant has no shell; `--no-sandbox` runs commands on the host, each asking |

`zavora-cli doctor` reports the sandbox and what to install.

Each archive contains two distribution layers:

- `zavora-cli`, with DOCX, slides, worksheet, and PDF MCP servers linked in;
- `libexec/zavora-cli`, with pinned computer-use and device-management
  companions built by `scripts/build_essential_companions.sh`.

The computer-use npm package is pinned to 7.1.0. Device management is built from
the exact audited v1.7.0 commit rather than a moving branch. Zavora resolves these
companions relative to its own executable before consulting its managed prefix or
`PATH`, and never treats a package manager such as `npx` as installation evidence.

`cargo install` can only install one Cargo binary and therefore receives the
linked office servers and embedded skills, not the release archive's companion
directory. npm and Homebrew both install the checksummed platform archive and
preserve its `libexec` payload, so their computer-use and device-management
companions are ready to configure without a compiler or package-manager fallback.

## Required Secrets

Optional publish steps run only when secrets are configured:

- `NPM_TOKEN`: stage `@zavora-ai/zavora-cli` for a maintainer to approve
- `HOMEBREW_TAP_TOKEN`: update `Formula/zavora-cli.rb` in `zavora-ai/homebrew-tap`
  (a PAT with `contents:write` on that repository; `GITHUB_TOKEN` cannot write to
  another repo)
- `CARGO_REGISTRY_TOKEN`: publish `zavora-cli` to crates.io from CI

Without these secrets, GitHub release artifacts are still produced — but the jobs
that need them now raise a workflow warning and record a line in the run summary
rather than passing quietly. A release that publishes nothing previously reported
those jobs green, which is how v2.0.0 was tagged with no assets attached and no npm
package published.

The two failure modes are not symmetric. A missing `CARGO_REGISTRY_TOKEN` simply
means crates.io is not updated. A published npm wrapper *without* release assets is
worse than no wrapper at all: the package installs, `postinstall` tries to download
`zavora-cli-<tag>-<platform>.tar.gz` from the release, and every install fails. So
`publish-npm` depends on `publish-release`, which depends on every `build` matrix
entry succeeding.

## npm publishing is staged, not direct

npm no longer accepts an unattended `npm publish` for this package. Following the
2026 supply-chain attacks, long-lived tokens that bypass 2FA were withdrawn, and a
trust relationship can be configured stage-only — in which case `npm publish` from a
workflow is rejected and only `npm stage publish` is accepted.

So the release workflow **stages** the wrapper. `npm stage publish` packs the
package and uploads it in a non-public state, and never prompts for 2FA, which is
what makes it usable from CI. The version is not installable at that point. A
maintainer then approves it, and approval *does* require 2FA — that is the whole
point: every release carries proof a human was present.

    npm stage list @zavora-ai/zavora-cli   # find the stage id
    npm stage view <stage-id>              # inspect the metadata
    npm stage download <stage-id>          # inspect the tarball
    npm stage approve <stage-id>           # publish; prompts for 2FA
    npm stage reject <stage-id>            # discard it instead

Approval cannot be automated, and not only by convention: short-lived tokens issued
through a trust relationship are permitted to run `npm stage publish` and
`npm publish`, but not any other `npm stage` subcommand. So `approve` is necessarily
a human action from a maintainer's own machine or npmjs.com.

Two consequences worth remembering. A green `publish-npm` job means *staged*, not
released — the run summary prints the commands to approve it. And `npm stage`
requires npm 11.19.0 or newer, which is why the job installs the CLI explicitly
rather than trusting whichever npm the runner image ships.

## Maintainer Release Steps

The linked worksheet stack has a strict upstream publish order because each local
path dependency is replaced by its matching registry version when Cargo packages
the next crate:

1. Publish `zavora-xlsx` 0.2.0 from the sibling `zavora-xlsx` repository.
2. Package and publish `excel-mcp-server` 0.3.0 from
   `mcp-servers/worksheet-mcp`.
3. Package Zavora only after both versions are visible in the registry index.

The linked servers' versions are named once, in `bundled_version!` in
`src/essentials.rs`; bump them there with the dependency in `Cargo.toml`
(`essentials::tests::bundled_versions_are_the_linked_ones` checks both agree
with `Cargo.lock`).

Then release Zavora:

1. Keep versions in sync:
   - `Cargo.toml`: `version = "X.Y.Z"`
   - `npm/zavora-cli/package.json`: `"version": "X.Y.Z"`
2. Run checks: `make dist-check`
3. Nothing to do for Homebrew by hand: the release workflow updates all four
   platform archive URLs and sha256 values in `zavora-ai/homebrew-tap`.
4. Commit, push, and create tag:
   - `git tag -a vX.Y.Z -m "zavora-cli vX.Y.Z"`
   - `git push origin main --tags`
5. Confirm the release workflow attached artifacts and checksums. The npm wrapper
   downloads these, so they must exist before the staged package is approved —
   approving first would publish a wrapper whose every install fails.
6. Approve the staged npm package: `npm stage approve <stage-id>` (requires 2FA).
7. Verify installs in clean environments:
   - `cargo install zavora-cli`
   - `npm i -g @zavora-ai/zavora-cli`
   - `brew install zavora-ai/tap/zavora-cli`
