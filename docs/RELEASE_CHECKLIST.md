# Release Checklist

Run this checklist before creating a `vX.Y.Z` tag.

## Code And Quality

- [ ] Scope matches planned release objective
- [ ] `cargo fmt --all --check`
- [ ] `cargo check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test`
- [ ] `make quality-gate`
- [ ] `make security-check`
- [ ] `make perf-check`
- [ ] `.cargo/audit.toml` reviewed; temporary ignored advisories still justified
- [ ] `cargo run -- eval run --dataset evals/datasets/retrieval-baseline.v1.json --output .zavora/evals/release-candidate.json --benchmark-iterations 200 --fail-under 0.90`
- [ ] Eval report reviewed and baseline updated in `docs/EVAL_BASELINE.md` (when release baseline changes)
- [ ] Guardrail regression tests reviewed (`cargo test guardrail_`)
- [ ] Sandbox: `zavora-cli doctor` on macOS reports `enforcer: seatbelt`; the CI `sandbox-linux` job passed with `ZAVORA_REQUIRE_ENFORCER=1`; the `windows` job passed
- [ ] Held calls: the process tests (`cargo test --test cli_contract`) pass, covering `ask` (exit 20), `server serve` (409), `mcp serve` and background agents
- [ ] Folder trust: a first run in a fresh clone with a project `.zavora/config.toml` asks before loading it

## Release Notes

- [ ] `CHANGELOG.md` updated
- [ ] `docs/GA_SIGNOFF.md` updated and signed for target release
- [ ] Known risks and mitigations documented
- [ ] Rollback plan documented

## Documentation

- [ ] `README.md` quickstart and command examples reflect current CLI behavior
- [ ] `make docs-check`: documented configuration loads, documented commands exist, and the removed 2.1 tool and flag names appear only on the pages that map them to 2.2
- [ ] Sprint/release docs reviewed: `docs/PROJECT_PLAN.md`, `docs/GITHUB_MILESTONE_ISSUES.md`
- [ ] Session retention and lifecycle command docs updated when relevant (`sessions list/show/delete/prune`)

## Tag And Publish

- [ ] Tag created: `vX.Y.Z`
- [ ] Tag pushed
- [ ] GitHub release artifacts generated
