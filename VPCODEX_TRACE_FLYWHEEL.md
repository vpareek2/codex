# VPCodex Trace Flywheel

This is the working spec for the local `vpcodex` harness. The goal is to turn tracing on once, keep coding normally, collect private traces for a few weeks, and only then decide how to convert the useful parts into training data and benchmarks.

The initial student target is DeepSeek V4 Flash served remotely from the DGX Spark. Local subagents should run on this Mac; the placeholder local model is Qwen 3.5 4B until a better choice is made. The trace schema should record actual model/provider/runtime metadata rather than assuming these choices are permanent.

## Current Direction

We are using a source fork instead of relying on shell environment state. The fork builds a separate `vpcodex` binary while leaving normal `codex` behavior pointed at the regular Codex home.

Key separation rules:

- `codex` keeps using `~/.codex` unless `CODEX_HOME` is explicitly set.
- `vpcodex` defaults to `/Users/veer/Master/lib/vpcodex/.vpcodex`.
- `.vpcodex/` is ignored and is the local private trace/config home.
- `CODEX_HOME` still wins when explicitly set, mainly for tests or one-off debugging.

## Implemented V0

The first implementation is deliberately simple:

```text
vpcodex startup
  -> ensure .vpcodex/ exists
  -> generate .vpcodex/hooks.json
  -> write hook trust state into .vpcodex/config.toml
  -> Codex hooks invoke `vpcodex trace-hook`
  -> trace-hook appends raw JSONL under .vpcodex/traces/raw/
```

Generated hooks currently cover:

- `SessionStart`
- `UserPromptSubmit`
- `PreToolUse`
- `PermissionRequest`
- `PostToolUse`
- `SubagentStart`
- `SubagentStop`
- `Stop`

The hidden internal command is:

```bash
vpcodex trace-hook
```

It reads a hook JSON payload from stdin, wraps it with local metadata, and appends one JSONL record. Hook failures are swallowed and logged so tracing does not break normal coding sessions.

## Local Output Layout

Current local output lives under:

```text
.vpcodex/
  config.toml                 # generated hook trust state
  hooks.json                  # generated hook config
  traces/
    raw/YYYY-MM-DD/<repo>/<session>.jsonl
    snapshots/YYYY-MM-DD/<repo>/<session>/
    transcripts/YYYY-MM-DD/<repo>/<session>.jsonl
    logs/trace-hook.log
```

Raw events include:

- schema version
- timestamp and event id
- repo name/root/branch/commit/dirty flag
- Codex session id and turn id, when present
- hook event name
- model and permission mode, when present
- transcript path, when present
- full original hook payload

On `Stop`, the recorder also tries to capture sidecars:

- `git-status.txt`
- `git-head.txt`
- `git-diff-stat.txt`
- `git-diff.patch`
- `git-diff-cached.patch`
- transcript copy, if a transcript path is present and readable

## Privacy Stance

For now, capture everything locally. This is intentionally private and local-first; raw traces should not be uploaded to cloud services. Later filtering can decide what is trainable, what becomes benchmark material, and what should be discarded.

Some repos may be trainable only as traces, not as source snapshots. That policy decision is deferred until there is real data to inspect. The capture layer should preserve enough provenance to make that filtering possible later.

## Future Processing Phases

These are intentionally not implemented yet.

1. Normalize raw hook streams into episodes.
2. Split some high-quality episodes into benchmark/holdout candidates.
3. Distill accepted episodes into training rows.
4. Build SFT / LoRA / OPSD / ECHO / preference / RL-ready datasets once we know what the trace distribution looks like.
5. Add repo-policy filtering for source snapshots versus trace-only usage.
6. Add remote DeepSeek V4 Flash provider config once the DGX Spark endpoint shape is fixed.
7. Add local subagent provenance once the Mac-local subagent model/runtime is selected.

## Validation Checklist

Build and test commands used for this stage:

```bash
cargo check -p codex-cli --bin vpcodex
just test -p codex-utils-home-dir
just test -p codex-cli
just bazel-lock-update
just bazel-lock-check
just fix -p codex-cli
just fix -p codex-utils-home-dir
just fix -p codex-image-generation-extension
```

Operational smoke test:

```bash
./target/debug/vpcodex features list
printf '%s' '{"hook_event_name":"UserPromptSubmit","session_id":"smoke-session","turn_id":"turn-1","cwd":"/Users/veer/Master/lib/vpcodex","model":"smoke-model","permission_mode":"default","prompt":"hello"}' \
  | ./target/debug/vpcodex trace-hook
```

Expected result:

- `.vpcodex/hooks.json` exists.
- `.vpcodex/config.toml` has trusted hook hashes for generated hooks.
- A raw trace JSONL file is created under `.vpcodex/traces/raw/...`.
- Synthetic smoke traces should be removed after verification so they do not pollute real data.

