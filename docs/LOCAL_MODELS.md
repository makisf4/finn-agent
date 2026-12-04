# Local OpenAI-compatible models

Finn supports local model servers that implement OpenAI's streamed Chat
Completions and function-tool formats. The CLI uses explicit environment
settings; the macOS, Windows, and Linux desktop apps now provide a Local
provider profile. It is intended for Ollama, LM Studio, and `llama.cpp` servers
on the same computer.

This is a protocol and security boundary, not a compatibility certification.
No named Ollama, LM Studio, `llama.cpp`, or model combination has a retained
live acceptance result yet. The example endpoints below show common local
conventions; they are not endorsements. The desktop connection check proves
only that the selected model produced Finn's inert streamed function call at
that moment.

## Desktop setup

In Settings, choose **Local model**, enter the loopback base URL and the exact
model ID loaded by the server, and declare vision only when that same model
accepts OpenAI-compatible image input. **Test & connect** sends a fixed
synthetic prompt and one inert nonce-bound function definition through the Rust
provider path. Finn executes no tool and sends no user task, document, mail, or
host-path content during this check. Tasks remain disabled when the check
fails.

The first desktop implementation supports keyless local servers. Authenticated
local endpoints remain available through the CLI and require a future
endpoint-bound desktop credential flow; Finn never reuses the OpenRouter key
for a local server.

Local mode is opt-in and never changes Finn's default OpenRouter profile or its
strict routing policy. For CLI use, configure all four local settings explicitly:

```sh
export FINN_PROVIDER=local
export FINN_LOCAL_BASE_URL="http://127.0.0.1:11434/v1"
export FINN_LOCAL_CAPABILITIES="chat,streaming,tools"
export FINN_MODEL="qwen3:8b"
cargo run
```

Before starting an interactive session, validate the configuration without
contacting the model server:

```sh
cargo run -- --check
```

The check applies the same local URL, model, capability, and credential rules
as normal startup. It exits nonzero for an invalid local configuration and
reports that OpenRouter server-side web tools are unavailable. For packaged
OpenRouter builds, the same check remains usable without an API key and reports
`OPENROUTER_API_KEY: missing` instead of failing.

For local mode, the startup and check output label the provider as local,
reasoning as not requested, and privacy as a loopback endpoint whose server
behavior Finn has not verified. OpenRouter's strict ZDR/data-collection request
object is not sent to a local server and is never claimed for local mode.

Typical base URLs are:

| Server | Example base URL |
| --- | --- |
| Ollama | `http://127.0.0.1:11434/v1` |
| LM Studio | `http://127.0.0.1:1234/v1` |
| `llama.cpp` | `http://127.0.0.1:8080/v1` |

The model name is server-specific. Install or load the model in its server
before starting Finn. Choose a model whose server implementation supports
streaming and OpenAI-style function tools. Declaring the three required
capabilities is an explicit compatibility assertion; Finn rejects incomplete
or unknown declarations instead of silently running without its tool boundary.

Add `vision` only when the same selected model accepts OpenAI-compatible image
input:

```sh
export FINN_LOCAL_CAPABILITIES="chat,streaming,tools,vision"
```

Without that declaration, pasted-image tasks fail before a provider request.
Local vision is pinned to the explicitly attested `FINN_MODEL`; a distinct
`FINN_VISION_MODEL` is rejected instead of routing data to a second undeclared
model. Local image generation is not part of this foundation.

## Network and credential boundary

- Local mode does not require an API key. An inherited `OPENROUTER_API_KEY` is
  ignored. If a loopback server requires bearer authentication, set the
  dedicated `FINN_LOCAL_API_KEY`; Finn sends it only to the validated local
  endpoint.
- `FINN_LOCAL_BASE_URL` must use `localhost`, an address in `127.0.0.0/8`, or
  `[::1]`. Finn normalizes `localhost` to `127.0.0.1`.
- Plain HTTP is rejected for every non-loopback provider URL. Embedded URL
  credentials, query strings, fragments, and non-HTTP schemes are rejected.
- Finn disables HTTP redirects for local provider traffic so a loopback server
  cannot redirect the request body to another host.
- Finn disables environment and system HTTP proxies for local provider traffic,
  so prompts and `FINN_LOCAL_API_KEY` go directly to the validated loopback
  endpoint.
- Local requests omit the OpenRouter `provider` and `reasoning` objects. They
  omit `Authorization` unless `FINN_LOCAL_API_KEY` is set. OpenRouter requests
  continue to send the strict zero-data-retention and `data_collection: deny`
  policy on every request and retry.

OpenRouter server-side web search and web fetch are unavailable in local mode.
Finn rejects those tasks clearly rather than sending OpenRouter-only tool
definitions to a local endpoint. Local filesystem and artifact tools retain the
same deterministic authorization and confirmation checks.

The `/models` command intentionally lists only `FINN_MODEL` in local mode.
OpenAI-compatible `/models` responses do not provide a reliable, common signal
for function-tool compatibility, so Finn does not present unverified local
models as compatible choices. Change `FINN_MODEL` and restart the CLI to switch
local models.
