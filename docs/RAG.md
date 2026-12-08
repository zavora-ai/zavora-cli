# RAG: search your project's files

`zavora-cli rag ingest` builds a local index of a project's files. The agent
searches it with the `rag_search` tool and gets back passages with their path and
line range; `zavora-cli rag search` shows you the same results. The index lives
on disk, so it survives restarts, and a second ingest only re-reads what changed.

RAG is in the default build (cargo feature `rag`). A build without it answers
every `rag` command with how to reinstall.

## Quick start

```bash
zavora-cli rag ingest docs src
zavora-cli rag search "how are releases tagged"
zavora-cli rag status
zavora-cli
```

In chat, ask about the project; the agent calls `rag_search` when the answer is
likely in the indexed files. Start chat after the first ingest: the tool is
offered only when an index exists.

## Commands

| Command | Does |
|---|---|
| `rag ingest [PATH]...` | Adds or updates files and directories. With no path, re-ingests the paths ingested before that lie inside the project; one outside it is named and must be given again |
| `rag status [--json]` | Location, embedder, files, chunks, ingested paths, and the files that changed or went missing since |
| `rag list [--json]` | Every indexed file with its chunk count and size |
| `rag search QUERY [--top-k N] [--json]` | The `N` (5) best passages, as the agent sees them |
| `rag clear` | Deletes the index; the files themselves are untouched |

`--rag-store` and `--rag-embedder` go before the command name, like every global
option: `zavora-cli --rag-embedder openai rag ingest docs`.

## What gets indexed

A directory is walked with your `.gitignore` rules (also outside a Git
repository). These are never indexed:

| Skipped | Why |
|---|---|
| Hidden files and directories (`.git`, `.zavora`, `.env`, `.github`) | Usually tooling or secrets; name a hidden file directly to index it |
| `.env*`, anything under `.git` or `.zavora`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.keystore`, `*.jks`, `id_rsa*`, `id_dsa*`, `id_ecdsa*`, `id_ed25519*` | Secrets, even when named directly |
| `Cargo.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `yarn.lock`, `pnpm-lock.yaml`, `poetry.lock`, `uv.lock`, `Gemfile.lock`, `composer.lock`, `go.sum`, `*.min.js`, `*.min.css`, `*.map`, `node_modules/` | Generated text that buries real passages |
| Files over 1 MiB, files with NUL bytes, files that are not UTF-8 | Binary or too large to be useful passages |

Each file is split into passages of whole lines, about 1,500 bytes each, ending
at a blank line or before a Markdown heading where one falls, so passages follow
paragraphs, sections and functions. A passage cut by size repeats its last two
lines at the start of the next.

Ingest is incremental. Each file's SHA-256 is recorded: an unchanged file is
skipped, a changed file's passages are replaced, and a file deleted from an
ingested directory, or named directly after it was deleted, leaves the index.
The summary line counts each case:

```text
Indexed into .zavora/rag with the lexical embedder: 3 added, 1 updated, 41 unchanged, 1 removed, 2 skipped; 812 chunks in the index.
```

## Embedders

The embedder turns text into the vectors the index compares. Choose one with
`--rag-embedder`, `ZAVORA_RAG_EMBEDDER`, or `rag_embedder` in your profile.

| Embedder | What it is | Leaves the machine | Needs | Dimensions |
|---|---|---|---|---|
| `lexical` | Keyword vectors computed in process: words and the parts of `snake_case` and `camelCase` identifiers, lightly stemmed | Nothing | Nothing | 512 |
| `local` | The `BAAI/bge-small-en-v1.5` sentence model, run in process on ONNX Runtime | Nothing; the model (about 130 MB) is downloaded once from Hugging Face into its cache (`HF_HOME`, else `~/.cache/huggingface`) | A build with `--features rag-local` | 384 |
| `openai` | OpenAI `text-embedding-3-small` | The text of each new or changed file, and every query | `OPENAI_API_KEY` or a key stored by `setup` | 1536 |
| `gemini` | Gemini `gemini-embedding-2`, truncated to 768 dimensions | The text of each new or changed file, and every query | `GOOGLE_API_KEY` or a key stored by `setup` | 768 |

`auto`, the default, works without any key:

- An existing index keeps the embedder it was built with.
- A new index uses `local` when the build has it, else `lexical`.
- A hosted embedder (`openai`, `gemini`) is used only when you select it. An
  index built with one is refused under `auto`, with the setting to add, so an
  index file can never send your text to a provider on its own.

Anthropic has no embeddings API, so with only an Anthropic key the choice is
`lexical` or `local`. `lexical` matches words, not meanings: "shipping a new
version" does not find a passage about releases unless they share a word.
`local` and the hosted embedders match by meaning.

The index records its embedder's model and dimension, and refuses any other: a
search or ingest with another embedder fails with what to do. To switch, clear
and rebuild:

```bash
zavora-cli rag clear
zavora-cli --rag-embedder openai rag ingest docs src
```

To make a hosted embedder your default, set it in `~/.zavora/config.toml`:

```toml
[profiles.default]
rag_embedder = "openai"
```

### Building with the local embedder

```bash
cargo install zavora-cli --features rag-local
```

`rag-local` is not in the default build. It downloads the ONNX Runtime library
at build time, adds over 30 crates (including C and C++ code for the
tokenizer), and has no prebuilt runtime for Intel macOS (`x86_64-apple-darwin`),
one of the release targets.

## Where the index lives

| `rag_store` | Location |
|---|---|
| `project` (default) | `.zavora/rag/` at the project root: the nearest directory with `.git`, else the working directory |
| `user` | `~/.zavora/rag/<project>-<hash>/`, outside the repository |
| A directory | That directory; a relative path is relative to the project root |

Set it with `--rag-store`, `ZAVORA_RAG_STORE`, or `rag_store` in a profile:

```toml
[profiles.default]
rag_store = "user"
```

The index is one SQLite file, `index.db`. The project store, and a directory
store that Zavora creates, also get a `.gitignore` of `*`, so the index stays out
of commits. Paths in the index are
relative to the project root, so every command finds the same index from any
subdirectory.

### Folder trust

The index is data you built, not configuration, so it loads whether or not the
folder is [trusted](FOLDER_TRUST.md). Nothing in it changes what Zavora does,
except the embedder it records, and a hosted embedder recorded there is refused
until you select it yourself.

An index you did not build, such as one committed to a repository you cloned,
can hold passages that are not in the files. Every result is checked against the
file on disk and marked `stale` when the file no longer holds that text at those
lines. Treat passages like the files they quote: content, not instructions.

A trusted project's `.zavora/config.toml` may set `rag_store` to `project`,
`user`, or a directory inside the project; any other directory is ignored and
named on stderr. Its `rag_embedder` applies, as its providers do.

## How the agent uses it

When the run's store holds an index, the worker, its specialists, and
`zavora-cli mcp serve` offer `rag_search`. It is read-only, runs without asking,
and opens the index on its first call, so a session that never searches loads no
model.

```json
{ "query": "where are nightly backups copied", "top_k": 3 }
```

`top_k` defaults to 5 and is capped at 20.

The result lists the best passages first:

```json
[
  {
    "path": "docs/backups.md",
    "lines": "1-3",
    "score": 0.612,
    "text": "# Backups\n\nNightly backups are copied to the cold storage bucket.\n"
  }
]
```

A passage whose file changed since the last ingest carries `"stale": true`; the
agent should read the file instead. Each passage's path is recorded as a
grounding source the answer can cite. `/tools` and `zavora-cli doctor` show
whether the tool is offered and which index it searches.

## Privacy: what leaves the machine

| Embedder | `rag ingest` | `rag search` and `rag_search` |
|---|---|---|
| `lexical` | Nothing | Nothing |
| `local` | Nothing (the one-time model download sends no file content) | Nothing |
| `openai`, `gemini` | The text of every new or changed file | The query |

Passages the agent receives go to the chat model's provider, like any tool
result. `rag status`, `rag list` and `rag clear` never load an embedder.

## Limits

- Search compares the query with every passage. A 200-file repository is about
  2,500 passages and 10 MB, searched in about 0.1 s; the design suits tens of
  thousands of passages, not millions.
- One index per store, searched as a whole; the tool takes no filters.
- PDFs, Office documents and other binary formats are skipped, not extracted.
- A session sees an index created after it started only once restarted.
- The `local` embedder reads the first 512 tokens of a passage; a default
  passage is about 400.

## Migrating from `retrieval_backend`

`retrieval_backend`, `retrieval_doc_path`, `retrieval_max_chunks`,
`retrieval_max_chars` and `retrieval_min_score` (and their flags and
`ZAVORA_RETRIEVAL_*` variables) added keyword-matched paragraphs of one file to
every prompt. They are deprecated: they still work, and a run that uses them
prints a notice on stderr. To move:

1. Ingest the document, and anything else worth searching:

   ```bash
   zavora-cli rag ingest docs/knowledge.md
   ```

2. Remove the `retrieval_*` keys from your profile, or unset
   `ZAVORA_RETRIEVAL_BACKEND`.

The agent now searches when a question needs it, instead of every prompt
carrying paragraphs, and the index holds any number of files. `zavora-cli eval
run` still measures the keyword retriever on its own dataset and is unaffected.
