# Finn Windows/Linux desktop shell

This directory contains the production Tauri 2 and React/TypeScript shell used
by the Windows and Linux internal betas. The separate macOS shell is implemented
in `macos/`.
The native shell can configure OpenRouter or a keyless OpenAI-compatible model
server on the same computer. Local endpoints are restricted to loopback, and
the user must explicitly declare whether the selected local model supports
vision input.

In a browser this remains a local UI preview that cannot read files, accept a
credential, or make network requests. Inside Tauri it uses the native
private-pipe and credential commands implemented by the Rust shell.

In the installed app, the composer can open an async native picker for up to
eight files or one folder and accepts native drag-and-drop within the composer.
The narrow picker command validates absolute regular-file/folder paths and
returns strings only; it does not read contents. The UI shows removable path
chips and includes the exact paths in the visible submitted task. Each path is
limited to 4 KiB of UTF-8 and the composed request remains limited to 64 KiB.

## Run the review build

Install Node.js, Rust, and the platform prerequisites from Tauri's setup guide,
then run:

```sh
cd desktop
npm ci
npm test
npm run build
npm run tauri dev
```

`npm run dev` opens the frontend in a browser for fast UI work and selects the
synthetic transport. `npm run tauri dev` runs it inside the native shell and
selects the production transport only when Tauri's runtime check succeeds. In
the browser preview, include `replace` or `overwrite` in a task to exercise the
correlated confirmation dialog.

## Security boundary

- Production assets load from the application bundle. A Rust navigation guard
  rejects remote pages, and the content-security policy has no general network
  destination.
- The frontend invokes only the named engine and credential commands exposed by
  the Rust shell. The additional picker command can select and validate paths
  but cannot read their contents. There is no generic shell, filesystem, or
  process API.
- `EngineFrameDecoder` accepts only bounded `FINN_EVENT` newline frames and
  validates every event at runtime.
- Desktop protocol 6 adds explicit provider configuration and exposes tool activity only as sanitized `step` events and
  a terminal `receipt`. Titles and kinds come from a fixed engine map; raw tool
  names, arguments, results, and the internal action journal never cross into
  the UI. A receipt contains at most 64 indexed steps. Titles are limited to
  160 UTF-8 bytes, artifact paths to 4 KiB, and optional artifact names to 255
  bytes. Longer tasks set `truncated` instead of returning an unbounded frame.
- Cancellation finalizes a running read-only step as cancelled and a running
  mutating step as uncertain. The receipt is emitted before the task's existing
  result, failure, or cancellation event, so every terminal task has one
  bounded recovery record.
- `DesktopSessionGuard` accepts task events and confirmation replies only for
  the active task. Cancellation, completion, and reset clear pending approval.
- The browser preview keeps the key field disabled and sends a fixed public
  sentinel only to its in-memory mock transport.
- The installed app sends a newly entered key to native Rust staging memory.
  `configure_engine` uses that candidate for preflight, and the native
  credential store replaces the prior saved key only after the UI receives the
  matching verified configuration. Failed candidates are discarded; stored
  credentials are never returned to JavaScript.
- A local-provider configuration contains only its loopback base URL, opaque
  model identifier, and vision declaration. The native wrapper neither loads
  nor serializes the saved OpenRouter credential for local configurations, and
  this milestone intentionally accepts no local authentication token.
- Before reporting readiness, the engine checks the selected provider. The UI
  presents this as a point-in-time configuration check rather than a claim that
  a local server will remain available. OpenRouter's check is a small model
  request and may incur the account's normal usage charge.
- Forgetting a key first disconnects the task controls, removes the current
  engine listeners, stops the engine, deletes the native credential, and starts
  a fresh engine without clearing the UI's protocol subscription.

## Integration boundary

`TauriEngineTransport` registers byte and close listeners before starting the
engine, feeds raw stdout bytes to `FinnProtocolClient`, routes configuration to
the credential-aware native command, and removes both listeners on stop or
close. `MockEngineTransport` remains isolated to browser previews and tests.

The bundled engine stores credentials in Windows Credential Manager or Linux
Secret Service without returning them to the web interface.

Finn is distributed under the [MIT License](../LICENSE). Keep third-party notices when distributing builds.
