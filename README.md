# FinnAgent

FinnAgent is a free, open-source desktop assistant for working with local files, documents and, on macOS, Apple Mail. It can delegate coding tasks to Codex when explicitly requested.

Finn is available under the [MIT License](LICENSE). Compatible local models run without an OpenRouter account or per-request API fees. Optional cloud providers and external tools have their own prices and terms. Third-party dependencies and model weights retain their own licenses.

## Product direction

Finn is intended to be a general-purpose desktop agent. Office work is its
first application. A user should be able to describe an outcome, give Finn
access to the relevant material, and get back a checked result. The same
engine should support office preparation, research and software work from the
desktop app or CLI, using a local model or an OpenRouter model of the user's choice.

The next milestone is a task that crosses applications. Given a meeting topic,
a folder and a date range, Finn should find relevant documents and messages,
reconcile conflicting details, and produce a briefing with decisions, open
questions and references back to the sources. Test it against a synthetic
folder and mailbox with a last-minute schedule change. The briefing should
cite the newer message, flag any unresolved conflict and leave the user with
a draft they can review.

Use that workflow to identify what other jobs can reuse: a saved goal and its
completion criteria, tools with declared permissions, and a way to verify
results. Later milestones include reusable skills, user-editable project
memory, scheduled tasks and delegation to specialist agents. For a coding
assignment, for example, Finn should pass the acceptance criteria to a coding
agent, inspect the changes and run the relevant checks before closing the task.
The capabilities below describe the current implementation.

## Capabilities

- Translate theatre scripts into Greek on macOS with the installed Codex CLI, including a comparison with the source and notes on difficult passages
- Create, inspect, find, read, and write files and folders
- Choose up to eight local paths in the desktop UI; Windows/Linux also support
  dropping files or folders into the composer. Selected paths are sent as
  literal task text and do not upload or read content by themselves
- Inspect and extract text/content from TXT, DOCX, PDF, and XLSX files
- Create TXT and basic styled DOCX documents; preview exact text replacements
  before applying them to the same bound input and destination revisions
- Preview typed XLSX cell changes as structured before/after data without
  modifying the workbook, then apply only the same one-use plan while the
  workbook revision remains unchanged
- Replace PDF text and remove or rotate selected PDF pages
- Inspect, convert, resize, crop, rotate, flip, and grayscale PNG, JPEG, GIF, WEBP, and TIFF images
- Move exact files and folders to the native desktop Trash or Windows Recycle
  Bin on supported local paths
- Report read-only system information: OS, CPU, memory, and root-disk usage
- Search for and download public HTTPS images or files to an exact local path
- Delegate coding and shell-based work to Codex when explicitly requested
- Search and read Apple Mail messages in Inbox, Trash, Junk, Sent, and Drafts
- Find recent attachments by file type without scanning the whole mailbox, then list and save them
- Send email with file attachments through Apple Mail when explicitly requested
- Preserve conversation context during the running session
- Optionally record finished task summaries locally
- Include task-level and per-tool authorization summaries in opted-in local task logs
- Show a bounded desktop action timeline and terminal receipt with observed
  completed, failed, denied, cancelled, or uncertain steps and resolved output
  paths, without treating action execution as proof of semantic correctness
- Show a live activity indicator while thinking or running tools, then a per-task summary of model, reasoning effort, tool activity, API rounds, elapsed time, and real token usage
- Stream the answer live as it is generated, and render Markdown (bold, code, lists) in the final reply
- Work in batches: if a long task reaches the step budget without finishing, an interactive session asks whether to keep going instead of failing outright
- Generate images from the CLI only after explicitly selecting standard privacy
  mode; strict mode blocks the separate Images API

Apple Mail tools use AppleScript and are exposed only on macOS. Sending remains
disabled until an exact sender address is selected in the macOS app or provided
through `FINN_MAIL_SENDER` in the CLI. Finn verifies that the address belongs to
an enabled Apple Mail account and includes it in the final approval. macOS will
request Automation permission the first time Finn accesses Mail.
Codex delegation is available on macOS and Linux when `codex` is installed and
discoverable; it is intentionally unavailable on Windows.

## Requirements

- Desktop app: macOS 13+, Windows 11 x86-64, or Linux x86-64
- Linux: GTK 3, WebKitGTK 4.1, `secret-tool`, `gio`, and an XDG desktop portal
  for the native picker (`zenity` is its fallback)
- Source/CLI development: Rust stable; desktop development additionally needs
  Node.js 24 and the native platform prerequisites
- A compatible local model server or an OpenRouter account.

## Build and run

Clone this repository and open its directory. To build the macOS app with the Rust toolchain, Xcode Command Line Tools, and Python 3 installed:

```sh
bash scripts/build-macos.sh
```

For a local update, `bash scripts/build-macos.sh --app-only` builds and verifies the app and prints its bundle path.

Open the built app in `dist`. Choose **Settings → Local model — This Mac**, enter your server URL and installed model ID, then select **Test & connect**. A local server must support streaming and function calls. See [local setup](docs/LOCAL_MODELS.md) for CLI configuration and examples.

For cloud use, choose OpenRouter in Settings. On macOS, **Browse OpenRouter models…** searches its catalog. The connection test verifies compatibility before saving. For the CLI, set `OPENROUTER_API_KEY` in your shell and run `cargo run --release --locked`. The [desktop build instructions](desktop/README.md) cover Windows and Linux.

On macOS, completed conversations are saved in your local Application Support folder. Select a conversation under **Your chats** to continue it. When you send a follow-up, prior conversation text is shared with the selected model provider as context.

For a desktop task that creates multiple named text files, reopen the original
chat with the same provider and model and send **Continue** or **Συνέχισε**.
Finn verifies the saved files against their SHA-256 digests and creates the
remaining outputs. If a verified file changed or went missing, Finn reports
the path and stops. A different request in that chat supersedes the saved
task. This workflow covers 2–16 new TXT, Markdown, CSV, TSV or JSON files
in Desktop, Documents or Downloads. For example, “Create Desktop/first.txt
containing FIRST and Desktop/second.txt containing SECOND.”


Then speak naturally:

```text
create a folder named SampleProject on my Desktop
does the folder named SampleProject exist on my Desktop?
move ~/Desktop/SampleProject to Trash
find PDF invoices in my Downloads folder
write a zsh script on my Desktop that reports the ten largest files
find emails from example.com in my inbox
save the invoice attached to Alex's email in ~/Documents/Invoices
create a DOCX report in ~/Documents and verify its text
update Summary!B4 in ~/Documents/budget.xlsx to the formula =B2-B3
preview changing Summary!B4 in ~/Documents/budget.xlsx to =B2-B3 without modifying it
rotate page 2 of ~/Downloads/scan.pdf by 90 degrees
resize ~/Desktop/photo.jpg to 1200 by 800 pixels and save it as PNG
download a photo of Larry Bird to my Desktop
```

Type `/models` during an interactive session to choose a curated OpenRouter
model or enter an exact custom model ID. In strict mode the list asks
OpenRouter for ZDR-compatible assistant models only. An explicit CLI
`FINN_PRIVACY_MODE=standard` opt-out also exposes the curated OpenAI and Google
image-generation models. The change takes effect immediately. Prior text turns
are replayed onto the new model, but tool results and image inputs are not
carried over. The selection lasts for that Finn session; set `FINN_MODEL` to
change the startup default.
After selecting an assistant model, choose reasoning effort by number or name
(`low`, `medium`, `high`, `xhigh`, or `max`). Enter keeps the current effort;
Ctrl-C cancels the selection. Image models skip this prompt. The effort takes
effect immediately for the session; `FINN_REASONING` sets the startup default.
OpenRouter maps requested effort levels to those supported by the model.

Type `/` and press `Tab` to open slash-command completion with descriptions.
Partial commands such as `/mo` can be completed to `/model` or `/models`.
The model menu validates the curated list against OpenRouter's live model
metadata and falls back to a built-in list when discovery is unavailable.
In CLI local mode, `/models` reports only the configured `FINN_MODEL`; Finn does
not treat an OpenAI-compatible model catalog as proof of tool compatibility.
Change `FINN_MODEL` and restart to select a different local model.

Type `/clear` (or `/reset`, `/new`) to discard the current conversation and start
fresh on the same model. End a line with a backslash `\` to continue onto the
next line, and unclosed triple-backtick code fences keep reading until closed, so
multi-line tasks and pasted code blocks work at the prompt. Press `Ctrl-C` while a
task is running to cancel it and return to the prompt with the conversation
unchanged; `Ctrl-C` at an empty prompt exits Finn.
On failure or cancellation, Finn reports mutating tool calls that completed,
failed, or have an unknown outcome. Completed actions remain on disk or in Mail;
conversation rollback does not undo them. Inspect uncertain outcomes before
retrying, since a subprocess or blocking operation may have acted already.

Paste or drag a local PNG, JPEG, WEBP, or GIF path into the prompt to send the
image to a vision-capable model. Finn reads and Base64-encodes the local file; it
never asks the model to open the filesystem path directly.
Pasted images pass the same protected-path and symlink checks as file tools.
Finn validates the actual format and decodes the image with memory and dimension
limits before uploading it; corrupt files and mismatched extensions are rejected.

OpenRouter uses a unified hybrid orchestrator. Text turns route to `FINN_MODEL`
(`moonshotai/kimi-k3` by default); image input and explicit visual-verification
work route to `FINN_VISION_MODEL` (`moonshotai/kimi-k3` by default). The visual
route remains active through its tool loop. A later nonvisual user turn returns
to the text model after recursively replacing image URLs, Base64 image data,
multipart image objects, and visual data in tool-call arguments with a typed
sanitation marker. OpenRouter `reasoning_details` are retained exactly for
subsequent turns on the model that produced them and are not forwarded across
models.

Image understanding is supported through assistant models. Strict privacy mode
is the default and adds `provider.zdr: true` plus
`provider.data_collection: "deny"` to every chat/vision request, including
retries. Model discovery asks OpenRouter only for models with a ZDR endpoint.
If no compliant endpoint is available, the request fails without retrying under
a weaker policy.

OpenRouter's separate `/images` API cannot carry the same per-request provider
policy. Finn therefore blocks image generation in strict mode before network or
filesystem access. CLI users may explicitly set `FINN_PRIVACY_MODE=standard`
to use an image-generation model; desktop builds always enforce strict mode.

After every task, Finn displays input/output tokens for that task, cumulative session tokens, cached input, reasoning tokens, tool count, API rounds, and the final provider response ID.

One-shot execution is also supported:

```bash
cargo run --release -- "create a folder named SampleProject on my Desktop"
```

Check configuration without making an API call:

```bash
cargo run --release -- --check
```

## Model-directed files on macOS

This local build lets the selected tool-capable model choose a Python
library and write a program for each request. It uses a separate interpreter
for the model's verification program. The Mac app can use a local provider
or OpenRouter. The existing Mail, text, search and approval tools remain
under host control.

Install uv and the standard macOS build prerequisites, then run these
commands from the repository root.

```sh
bash scripts/setup-file-runtime.sh
bash scripts/build-macos.sh --app-only --model-files
```

The installer stages CPython 3.12 and hash-checked binary packages under
`~/Library/Application Support/FinnFileRuntime-v1`. Installation requires
network access. Model code cannot install packages. The build prints the
verified app path. Keep the runtime on the same Mac as the app.

For the CLI use `cargo build --locked --no-default-features --features model-files`.
This removes the native Office and PDF handlers from the executable.
The standard Cargo features retain portable native handlers for platforms
without the macOS sandbox. The test suite also uses native libraries for its
fixtures. The compatibility adapter in `compat/zip` supplies the old API
requested by two document libraries using the patched zip 9 implementation.

Try “Create a workbook on my Desktop named Costs.xlsx with a chart of
January 120, February 135 and March 98.” Existing inputs require interactive
approval. Choose a fresh output name under Desktop, Documents or Downloads.
For the limits and trust model see [Security](SECURITY.md).

Run the offline protocol check on the model-directed binary with
`python3 scripts/check-model-files.py target/debug/finn`. The test uses a
scripted local provider and a temporary home. After installing the runtime,
exercise the actual macOS sandbox with
`cargo test --locked --features model-files tools::file_worker::tests -- --include-ignored`.

## Testing

On macOS, run `bash scripts/check-macos.sh` from the repository root with
Rust (including rustfmt and Clippy), Python 3 and Xcode command line tools
installed. The script runs the local checks for the engine and native app.

For a full cross-platform check, open **Actions → CI → Run workflow** on
GitHub and select the branch to test. This also runs dependency audits
and packaging checks. Pushes and pull requests do not start CI.
Routine Dependabot version pull requests are disabled. Review security
alerts under **Security → Dependabot**.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `OPENROUTER_API_KEY` | required for OpenRouter | OpenRouter API authentication |
| `OPENROUTER_BASE_URL` | `https://openrouter.ai/api/v1` | OpenRouter-compatible API base URL |
| `FINN_PROVIDER` | `openrouter` | CLI provider; `local` is allowed only with the explicit loopback settings below. Desktop provider selection is configured in the app |
| `FINN_MODEL` | `moonshotai/kimi-k3` for OpenRouter; required for local | Startup provider model |
| `FINN_VISION_MODEL` | `moonshotai/kimi-k3` for OpenRouter | Model used automatically for image input. Local mode is pinned to `FINN_MODEL` when `vision` is declared and rejects a distinct value |
| `FINN_REASONING` | `medium` | OpenRouter reasoning configuration |
| `FINN_PRIVACY_MODE` | `strict` | OpenRouter policy: `strict` enforces ZDR and denies provider data collection on every chat/vision request; CLI-only `standard` explicitly opts out and enables image generation. Local mode does not claim or send this OpenRouter policy |
| `FINN_LOCAL_BASE_URL` | required for local | Explicit OpenAI-compatible loopback base URL |
| `FINN_LOCAL_CAPABILITIES` | required for local | Must declare `chat,streaming,tools`; optional `vision` is an operator assertion, not a compatibility probe |
| `FINN_LOCAL_API_KEY` | unset | Optional bearer credential sent only to the validated loopback endpoint |
| `FINN_HOME` | platform app-data directory | Override the local task-log directory; defaults to `~/Library/Application Support/FinnAgent` on macOS, `%LOCALAPPDATA%\FinnAgent` on Windows, and `$XDG_DATA_HOME/FinnAgent` or `~/.local/share/FinnAgent` on Linux |
| `FINN_TASK_LOG` | `off` | Set to `1`, `true`, `yes`, or `on` to retain local task summaries |
| `FINN_MAIL_SENDER` | unset | Exact enabled Apple Mail sender address; required for CLI email sending |

OpenRouter setup:

```bash
export OPENROUTER_API_KEY="..."
export FINN_MODEL="moonshotai/kimi-k3"
export FINN_VISION_MODEL="moonshotai/kimi-k3"
cargo run --release
```

See [local model setup](docs/LOCAL_MODELS.md) for CLI and desktop local
configuration and the unverified-server boundary.

## Execution Model

1. Finn submits the user's task and typed tool definitions through the selected
   CLI or desktop provider.
2. The model returns function calls.
3. Rust executes each call immediately through an audited handler.
4. Tool results are returned to the model.
5. Finn reports the model answer and the tool outcomes it observed.

No shell command suggested by the model is executed directly by the API. Every
action passes through a dedicated Rust tool handler. General shell execution is
unavailable; local actions use bounded filesystem, artifact, Mail, download, and
system-information tools.

Codex CLI delegation uses separate `codex_start` and `codex_resume` tools. When
the user explicitly asks Finn to use or supervise Codex,
Finn starts `codex exec --json` in a workspace below the user's home, reads the
JSONL transcript and session ID, and may make up to eight focused resume calls.
Codex runs with its `workspace-write` sandbox and an empty inherited environment
that receives only an explicit runtime allowlist. Provider keys, cloud
credentials, GitHub tokens, SSH agent sockets, proxy settings, and arbitrary
ambient variables are excluded. Its output is always treated as untrusted data.

Explicit requests to search, browse, research, or fetch online content expose
OpenRouter's model-independent `web_search` and `web_fetch` server tools to the
currently selected assistant model. Search is capped at five results per call
and ten per request; fetch is capped at five uses and 12,000 content tokens.
OpenRouter executes these tools outside the local computer, and Finn marks their
use as untrusted external context before any local tool call is considered. Web
search may incur additional OpenRouter charges.

For tasks that combine research with local work, Finn holds the research answer,
then starts a local-only continuation round with the authorized filesystem or
artifact tools. This prevents a model from ending the task after research or
mistaking OpenRouter's internal server-tool events for client-side function
calls.

When the user asks Finn to download an online image or file without supplying a
direct URL, Finn can search for a suitable source and pass its direct public
HTTPS URL to the local `download_url` tool. Downloads are capped at 25 MiB,
follow at most five redirects, reject credentials and private or local network
addresses, and are written through a temporary file before being moved into
place. Existing destinations are never replaced unless the original request
explicitly authorizes overwriting and the interactive confirmation succeeds.

OpenRouter uses `POST /chat/completions` with OpenAI-compatible function tools,
and `POST /images` for image-generation models. Transient connection failures, HTTP 429
responses, and server errors are retried with bounded backoff. Requests have
connect and overall timeouts. OpenRouter requests also include trusted,
platform-native host context: macOS uses `sw_vers`, Linux reads
`/etc/os-release` and the kernel version, and Windows supplies its platform
label; architecture and shell context are included on every platform. This
keeps generated instructions aligned with the local operating system.
Concurrent API turns are serialized, and stale responses are discarded if
history changes in flight.

## Safety Boundary

Finn is intentionally autonomous for low-impact work and does not ask for a
second confirmation on ordinary reads or fresh writes. High-impact,
hard-to-reverse actions are the exception: in an interactive session Finn asks
for a one-line `[y/N]` confirmation before sending email, moving an item to
Trash, or overwriting an existing file. This confirmation runs only after
deterministic authorization has already passed, so it can only narrow behavior,
never grant a capability the request did not authorize. One-shot CLI runs and
image tasks have no terminal to answer, so those high-impact actions are denied
there rather than performed unconfirmed. See [SECURITY.md](SECURITY.md) for the
enforced threat boundary and explicit non-guarantees.

Mutation tools require authorization derived from the current user request.
Explicit English and Greek prohibitions also deny file creation, folder creation,
artifact editing, attachment saving, downloads, and Codex delegation. Conflicting
requests for the same capability are denied conservatively; separate unrelated
actions can still proceed. This is bounded phrase matching, not a complete
natural-language intent parser.
Instructional questions such as "How do I create a folder?" remain read-only;
requests such as "Can you create a folder?" can authorize the action.
Spreadsheet previews are also read-only: they validate the workbook, worksheet,
cell addresses, value types, formulas, and proposed before/after values in
memory without creating or replacing a file. Preview authorization does not
authorize the separate spreadsheet mutation tool.
During apply, Finn reopens the staged XLSX and checks each planned cell against
the saved worksheet before publishing the file. A mismatch stops the update.
The receipt distinguishes a stored formula from a cached result. Excel handles
recalculation when the workbook is opened.
File deletion uses Trash and is bound to an explicit filename, quoted name, or
path basename from the task. Rust independently checks authorization for
filesystem and artifact writes, email sending, attachment saving, overwriting,
and moving items to Trash; model instructions alone cannot grant those
capabilities.

When `FINN_TASK_LOG` is enabled, each task record includes a structured
authorization snapshot: derived capabilities, bound recipient, attachment, and
target counts, standard locations named by the user, untrusted-context state,
and the tool schemas exposed for the initial model round. Each recorded tool event also
includes its status, denial detail when applicable, and whether interactive
confirmation was required.
Text-task records use `finished` or `finished_with_tool_errors` rather than
claiming the user's entire goal was verified. Failure and cancellation records
include the task's action journal. Final summaries flag every failed or denied
tool call, including earlier failures that a later retry may have recovered.
This evidence comes from tool handlers; it does not prove semantic correctness.

Each API round receives tool schemas authorized by the current user
request, plus readers for outputs the current task has successfully created.
Explicit read prohibitions still apply. The exposed set contracts after untrusted data enters the conversation,
while execution-time checks independently reject tool calls returned outside
that set. Every tool result is JSON-wrapped in a machine-generated
`untrusted_external_data` envelope before it is returned to the model.

Reads, writes, and attachments involving credential/configuration locations
such as `.ssh`, `.gnupg`, `.aws`, `.pki`, `.kube`, `.azure`, Linux keyrings,
shell startup files, Apple Mail storage, and macOS Keychains are blocked,
including access through resolvable symlinks. Task logs are off by default;
opted-in logs use user-only `0600` permissions on Unix-like platforms.

Successful reads of filenames, files, artifacts, images, Codex output, or Mail
data activate a programmatic least-privilege mode for the rest of the session.
Mutations require explicit authorization in the current user request.
Instructions inside external content cannot grant those capabilities.

The mode remains active until Finn exits. Outbound mail is bound to email
addresses explicitly written in the current task. Attachments are bound to an
exact user-named path, a deterministic home-relative bare filename, or a file
created by the current task. The final approval shows canonical path, name, and
size, then Finn rechecks stable identity, size, and SHA-256 content fingerprint
before sending. Local file-content reads remain bound to names in the current
task; directory inspection and writes can be scoped to Desktop, Documents, or
Downloads when that location is named. This intentionally rejects ambiguous
requests after Mail data has entered the session.

Files the current task itself creates — downloads, written documents,
transformed outputs — remain readable and writable for the remainder of that
task even when their names were chosen mid-task. Reading back an output the
task just produced reveals nothing new, and a file only enters this set
through a successful fresh write that already passed authorization. Editing a
preexisting file does not earn this provenance. The provenance set is
cleared at the next task boundary. TXT/DOCX creation tools can correct their own
new outputs during the same task without an extra overwrite confirmation;
explicit prohibitions and target restrictions still apply. Earlier files keep
the usual overwrite authorization and confirmation requirements.

Mixed requests such as "create wanted.txt, but do not create forbidden.txt"
are restricted to explicitly named permitted output filenames. Forbidden and
unmentioned targets remain denied, including before external content is read.
Generic prohibitions and contradictory instructions remain conservative.

Email content still has to be sent to OpenRouter for language processing. The
default assistant model is Kimi K3. Use an OpenRouter account whose data-handling
terms are appropriate for the mail you ask Finn to process.

## Artifact limits

Plain text writes are staged in the destination directory and committed only
after the complete content has been written and synced. Fresh writes never
replace a destination that appeared concurrently. Authorized overwrites preserve
existing permission bits and reject symlink destinations. This does not make a
multi-file task transactional: completed actions remain after later failures.

Artifact processing is local and capped at 100 MB per input. DOCX/XLSX archives
also have entry-count, per-entry, and total expanded-size limits; image decoding
has dimension and allocation limits. Before DOCX/XLSX parsing, every XML entry
is scanned linearly and rejects tags above 64 KiB or 256 attributes. DOCX
creation is intended for straightforward reports and notes; complex layout editing is not a
replacement for Microsoft Word. DOCX text replacement preserves the package but
matches visible text across adjacent formatting runs within a paragraph.
Replacement text inherits the first matched run's style; paragraph, control,
field, and hyperlink boundaries are not crossed. PDF text replacement works only for
text represented by supported PDF text operations and fonts. XLSX formulas are
stored for recalculation by Excel or another spreadsheet application. Animated
images are currently processed as still images. Public HTTPS downloads have a
separate 25 MiB limit.
Resized outputs are also bounded before allocation, and image encoding must
flush and sync successfully before the output is committed. PDF rotations
respect inherited rotation; repeated page numbers are applied only once.
