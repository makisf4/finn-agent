# FinnAgent Security Model

Finn is a single-user local desktop assistant. Model output and all content read
from files, filenames, images, Mail, and command output are untrusted.

## Model-directed macOS file processing

The model-files build accepts untrusted Python source. A trusted bootstrap
loads the isolated interpreter with a clean environment and applies a
deny-by-default macOS sandbox before importing third-party packages or
reading the request. An unavailable sandbox aborts the operation. Python
can read runtime and system libraries, its job folder and approved input
copies. Writes are confined to scratch space. Network access, launching
processes and modifying originals are denied. The app and runtime must
remain trusted. The sandbox uses a macOS-specific API and must be retested
after OS changes.

The Rust host authorizes each path, requests approval for inputs outside the
current task, and restricts output to a new regular file in a supported
location. A fresh worker gets a read-only candidate for model-authored checks.
A passing check measures only what the model tested. It cannot establish
semantic correctness or absence of active content. Treat outputs as untrusted.
Analysis can be sent to the configured provider, including a cloud provider.
Choose a local model for sensitive data.

Each invocation accepts up to eight inputs totaling 32 MiB, one output
up to 32 MiB and 32 KiB per diagnostic stream. Each process has 15 CPU
seconds and a 30-second wall deadline. The parent samples resident memory
and scratch space at 100 ms intervals with 512 MiB and 96 MiB thresholds.
These sampled limits permit short bursts. Scratch directories are temporary.
The local macOS build omits the native Office handlers discussed below.


## Enforced boundaries

- Each API round exposes only tools authorized by the current user request.
- Every returned tool call is checked again before execution.
- External tool results are JSON-wrapped as data and permanently taint the
  current session.
- After tainting, filesystem access is restricted to filenames or standard
  locations named in the current request.
- Outbound recipients and attachment filenames are bound to values explicitly
  written by the user.
- Desktop file/folder pickers return bounded absolute paths only. They do not
  read file contents or grant a capability by themselves. Each selected path is
  shown to the user and inserted literally into the task sent to the configured
  model provider; later reads and mutations still pass the normal authorization,
  protected-path, symlink, and confirmation checks.
- Trash operations are bound to an explicit filename, quoted name, or path
  basename written by the user.
- Overwrites, deletion, attachment saving, filesystem mutation, and artifact
  mutation require current-request authorization.
- High-impact, hard-to-reverse actions (email send, move to Trash, overwriting
  a file that predates the current task) require an additional interactive confirmation that runs
  only after authorization passes. Confirmation can only deny an already
  authorized action; it never grants one. Non-interactive runs (one-shot CLI,
  image tasks) deny these actions instead of performing them unconfirmed.
- Credential paths and resolvable symlinks into protected locations are denied.
- Pasted image inputs use the same protected-path check and must match their
  declared image format and decode within memory and dimension limits.
- Explicit negation denies creation/editing, attachment saving, downloads, and
  Codex delegation in English and Greek. Contradictory requests for the same
  target fail closed. Mixed positive and negative local-file requests have a
  narrow filename whitelist when both destinations and prohibitions are named;
  generic prohibitions remain denied. This scope also applies before untrusted
  mode activates and before task provenance. Phrase matching remains an
  imperfect intent heuristic; this is not a general natural-language parser.
- Instructional question prefixes (for example, "how do I" and "πώς μπορώ")
  do not grant mutation or Codex capabilities; "can you" requests still can.
- Plain text writes use synced temporary files in the destination directory;
  fresh writes commit without clobbering and overwrites reject symlinks.
- Updating a workbook that existed before the current task requires overwrite
  authorization and interactive confirmation. Workbooks created by the current
  task can be filled in subsequent tool calls without an extra confirmation;
  that provenance is cleared at the next task.
- General shell execution is unavailable. Local actions use dedicated bounded
  tools; Codex delegation is separately authorized and sandboxed.
- Desktop protocol 5 maps tool activity to fixed public action labels and sends
  at most 64 bounded steps plus one terminal receipt. It never exposes raw tool
  names, arguments, results, document/email contents, delegated prompts, or the
  internal recovery journal. Only allowlisted mutation tools may attach a
  resolved artifact path. Unknown future tools default to a possibly mutating
  action so interruption is reported as uncertain.
- Desktop protocol 6 exposes two explicit provider profiles and never falls
  back between them. Local desktop endpoints must resolve to loopback, disable
  proxies and redirects, and receive neither the saved OpenRouter credential
  nor OpenRouter-only request fields. Before enabling tasks, Rust requires a
  correct streamed call to a nonce-bound inert tool. The probe contains no user
  task, file, mail, or host-path content and never executes the tool.
- Codex delegation is a separate, explicitly authorized capability. Codex runs
  in `workspace-write` mode inside a non-hidden directory below the user's
  home; symlink escapes are checked before workspace creation, provider API
  keys are removed, output is bounded and tainted, and only sessions started by
  the current Finn process may be resumed. Each session permits at most eight
  resume calls.
- Explicit web requests may expose OpenRouter's server-side web search and fetch
  tools to the selected model. Results and fetched page contents are untrusted,
  bounded external data; detected web-tool use taints the Finn session before
  local function calls execute. The requests run on OpenRouter infrastructure,
  not as unrestricted network access from the local computer.
- Mixed web/local tasks transition to a local-only model round after research.
  OpenRouter server-tool events are removed from the client function-call loop;
  local mutations remain limited to capabilities explicitly derived from the
  original user request.
- Task provenance: files a task itself creates through authorized writes stay
  readable and writable for the remainder of that task, even under
  untrusted-context restrictions, unless the user explicitly forbids reading
  or modifying them. Reading back a task's own output reveals
  nothing the model did not already hold, and the provenance set is populated
  only from successful tool results, never from model claims. It is cleared
  at the next task boundary. Successful edits to preexisting files do not earn
  this provenance. TXT/DOCX creation tools may repair their own newly created
  output within the same task without another confirmation; they cannot use
  this exception on preexisting or previous-task files.
- OOXML inputs are scanned before parsing. XML tags larger than 64 KiB or with
  more than 256 attributes are rejected before upstream document libraries see
  the content.

## Desktop transport and credentials

The native app bundles its engine and talks to it through private inherited
pipes, with no local network listener. The OpenRouter key is saved in macOS
Keychain, Windows Credential Manager, or Linux Secret Service and passed to the
engine through the private configuration message, never command arguments or
environment variables. No plaintext credential fallback is used. The app
strips inherited OpenRouter/Finn development overrides. The native macOS app
validates a key through an ephemeral HTTPS session before saving it. The
Windows/Linux shell currently validates only key shape and discovers an invalid
or unauthorized key on the first provider request; adding a bounded provider
preflight remains release work. Finn does not enable response caching.

The Linux adapter invokes the fixed `/usr/bin/secret-tool` path, writes secret
bytes only to its stdin, zeroizes buffers, and fails if Secret Service is not
available. Linux Trash uses the fixed `gio trash -- <path>` argument boundary
and has no permanent-delete fallback. Windows Recycle Bin behavior uses the
native guarded adapter described in the Windows beta documentation.

The app's confirmation bridge uses monotonically increasing request IDs and a
task identifier. Stale replies cannot approve a different action. Cancellation
clears pending confirmations and preserves the engine's existing action-recovery
behavior. App approvals never bypass tool authorization. Conversation text is
not automatically saved, and inherited CLI task-log opt-ins are disabled for the
app. Exporting a conversation remains an explicit local user action.

Selecting a path therefore discloses that path string to the configured model
provider when the task is submitted. File contents leave the machine only if a
subsequent authorized tool reads them and the agent sends the resulting bounded
content in a later model request.

## Non-guarantees

- Desktop builds enforce strict OpenRouter routing on every chat and vision
  request with `provider.zdr: true` and `provider.data_collection: "deny"`.
  Retries reuse the same request policy, and a missing compliant endpoint is a
  hard failure. The CLI defaults to the same policy when it uses OpenRouter;
  only an explicit `FINN_PRIVACY_MODE=standard` setting disables it.
- CLI local mode never contacts OpenRouter and therefore sends no OpenRouter
  provider-policy object. It accepts only a configured loopback endpoint,
  disables proxies and redirects, and treats the local server and model as an
  operator-controlled trust boundary. The current capability declaration is
  configuration, not an active compatibility attestation.
- Finn still sends requested content to OpenRouter and a compliant selected
  model provider for processing. Strict routing is a retention/training control,
  not local inference or an EU-residency guarantee.
- Image generation is disabled in strict mode because OpenRouter's separate
  Images API cannot enforce the same provider policy per request. It is
  available only after an explicit CLI opt-out to standard mode.
- Prompt injection can still influence wording or factual conclusions inside an
  action the user already authorized. Deterministic controls prevent capability
  expansion; they cannot prove semantic correctness. Authorization is inferred
  from natural language and is therefore not provably precise; the interactive
  confirmation gate and execution-time checks are the mitigations, not a proof
  of intent.
- Codex CLI remains an autonomous subprocess. Finn reviews completed JSONL
  turns and can resume them, but it does not relay interactive permission
  prompts while a Codex turn is running. Delegation clears the inherited
  environment and restores only an explicit cross-platform runtime allowlist;
  API keys, cloud credentials, GitHub tokens, SSH agent sockets, proxy settings,
  and arbitrary ambient variables are excluded.
- Outbound Apple Mail attachments must resolve to the exact path named by the
  user, the deterministic home-relative bare filename, or a file created by
  the current task. Approval lists canonical path, filename, and byte size.
  Stable file identity, size, and a SHA-256 content fingerprint are rechecked
  immediately before sending.
  This narrows substitution risk but cannot remove the final OS-level race
  between that check and Apple Mail opening the file.
- Plain-file reading rejects symlinks and special files and streams only the
  configured prefix. Directory/search tools cap traversal depth, scanned
  entries, retained results, and elapsed time. Dropping a recursive-search
  future signals its blocking worker, which stops at the next traversal
  boundary and reports incomplete results when it returns normally.
- XLSX updates and TXT/DOCX replacements require an opaque, one-use preview
  capability held only for the current task. The engine binds the exact plan,
  content revision, destination state, and destination-parent identity. Apply
  revalidates those values and publishes a previewed-absent destination with
  no-clobber semantics. The preview capability contains no encoded document
  content or revision digest.
- Revision-bound publication uses same-directory hard links for portable
  no-clobber behavior. A filesystem that does not support them fails closed.
  Replacing an existing destination uses a claim/verify/publish sequence and
  preserves an opaque recovery backup when restoration cannot finish safely;
  portable Rust does not make that full multi-step sequence crash-atomic.
- Tool handlers enforce their own bounds for paths, document and mail text,
  collections, projected document output, and download URLs. JSON schemas guide
  the model but are not treated as an execution-time resource boundary.
- OpenRouter web search and fetch are beta provider capabilities whose API,
  availability, source coverage, and pricing may change independently of Finn.
- Path canonicalization reduces symlink attacks but does not eliminate every
  possible local time-of-check/time-of-use race.
- Action receipts report the execution state Finn observed. A completed step
  does not prove that generated content is correct or useful; an uncertain step
  requires inspection before retrying.
- A successful local preflight proves only that the selected endpoint/model
  handled Finn's current streaming function-call shape at that moment. Finn
  does not verify the local server's logging, plugins, retention, or network
  behavior outside the loopback connection it opens.
- Local malware running as the same OS user is outside Finn's trust boundary.

Start a new Finn session when moving from untrusted-content review to an
unrelated task.

## Reporting

Do not include API keys, email contents, or private documents in a public issue.
Provide a minimal reproduction using synthetic data and identify the Finn
version shown by `finn --check`.
