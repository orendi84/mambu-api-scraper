# AGENTS.md: mambu-api-scraper

Instructions for any coding agent (Claude Code, Codex, Cursor, Gemini, Perplexity) working in this repo.

## Purpose

Rust CLI `mambu-api-tools` that fetches, diffs and scores Mambu's OpenAPI documentation. It reads the per-resource OpenAPI 3.x specs from the `/api/openapi/resources` discovery endpoint. Subcommands: `fetch` (all resource specs, writes JSON, Markdown and a merged OpenAPI document), `diff` (structural changelog between snapshots, optional non-zero exit for automation) and `scorecard` (documentation quality per resource and overall). The repo is public.

## Layout

- `src/`: `main.rs`, `cli.rs`, `fetch.rs`, `http.rs`, `merge.rs`, `diff.rs`, `scorecard.rs`, `render.rs`, `common.rs`, `logging.rs`, `pyfmt.rs`, `lib.rs`.
- `tests/`: `cli.rs`, `fetcher.rs`, `diff.rs`, `merge.rs`, `scorecard.rs`, `fixtures/`, `golden/`.
- `.github/workflows/ci.yml`: fmt, clippy, test.

## Commands and gates

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

All must pass before merge, together with a clean `codex review --base origin/main`.

## Guardrails

- Credentials go in the `MAMBU_AUTH` environment variable, never in `--auth` on a command line, and never in logs or output.
- Never mutate example, default or `x-` payloads from the specs (see PR history).
- Update golden files only when the output change is intended, and explain it in the PR.

## Standing rules

- Rust is the default language for new tools, CLIs and backends whenever it makes sense. Write efficient, well-tested code.
- Security and performance are very important in every plan, change and review.
- Coding loop: Gemini 4 Neon plans, Claude Code builds, Codex reviews read-only with `codex review --base origin/main`. Squash-merge through a pull request only after the Codex review is clean and the local gates pass. GitHub Actions is currently blocked by billing, so local gates plus the Codex review are the merge gate.
- Dependabot pull requests are merged only with Gary's explicit yes.
- Never force-push, and never push directly to `main`. Work on a branch and open a pull request.
- No secrets (keys, tokens, passwords, credentials) in code, commits, command lines or logs.
- Never use the em dash character (U+2014) in anything written. Use commas, colons or hyphens.

## Keeping this file current

Any pull request that changes commands, structure, dependencies, workflow or rules must update `AGENTS.md` in the same pull request.
