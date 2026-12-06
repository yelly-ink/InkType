# InkType — Product and Architecture Design

**Tagline:** Type less. Express more.

**Status:** Design draft · December 5, 2026  
**Product family:** YellyInk  
**Initial platform:** macOS  
**Proposed license:** MIT  
**Proposed repository:** `yelly-ink/InkType`

## 1. Product vision

InkType (formerly Typist) is an on-device, Tab-free AI typing engine. It lets people express their ideas instead of typing every word. It works across supported desktop applications without requiring users to switch to a chat interface, copy and paste, or repeatedly press Tab to accept suggestions.

InkType is an independent companion to InkButton: InkButton reimagines how users perform actions; InkType reimagines how users enter content.

## 2. Core capabilities

All generative capabilities use the system-provided on-device Apple Foundation Model through the Foundation Models framework. V1 requires neither a specialized small language model nor a cloud inference service.

| Capability | Input | Output behavior |
| --- | --- | --- |
| Word completion | Partial word and nearby context | Insert only the missing word suffix or requested word |
| Sentence completion | Partial sentence or shorthand gist | Complete the sentence |
| Paragraph completion | Gist, outline or partial paragraph | Generate one coherent paragraph |
| Refine | Selected text or an explicitly identified text range | Replace the original with improved text, preserving meaning |
| Code completion | Code prefix and available surrounding context | Insert a contextually appropriate code snippet |
| Code execution | Explicit user request and a code artifact | Execute through an authorized, isolated host runner; separate from completion |

Code execution is a separate capability under consideration, not something the language model itself performs. Its scope, supported languages, permissions and execution environment remain to be specified. Automatic execution is not part of V1 completion behavior.

## 3. Tab-free interaction

The user types normally or writes the gist of what they want to say. A configurable trigger requests a completion or refinement. InkType identifies the operation, gathers minimal context, invokes the local model, validates the result and inserts or replaces text in the original application.

A deliberate trigger may authorize automatic insertion without an additional Tab confirmation. Speculative suggestions alone do not authorize changing text. Every insertion or replacement should be undoable, and stale results must never be written into another application or a changed text range.

### Illustrative interaction examples

| Mode | User input | Example result |
| --- | --- | --- |
| Word | `The architec` + trigger | `The architecture` |
| Sentence | `Could you please send me` + trigger | `Could you please send me the updated design document?` |
| Paragraph | `gist: project delayed; dependency; Friday update` + trigger | `The project is currently delayed due to an outstanding dependency. We will provide an updated timeline on Friday.` |
| Refine | Select `We need fix this soon.` + trigger | `We need to fix this soon.` |
| Code | `fn add(a: i32, b: i32) -> i32` + trigger | A function body consistent with the surrounding Rust code |

Examples illustrate intended behavior, not guaranteed model output. The exact separators, shortcuts, default operation and trigger precedence are open design decisions. Ordinary punctuation should not accidentally trigger generation.

## 4. System architecture

```mermaid
flowchart TD
    A[Supported macOS applications] --> B[Universal Input and Context Engine]
    B --> C[Trigger and Intent Engine]
    C --> D[Operation and Prompt Builder]
    D --> E[Apple Foundation Models Runtime]
    E --> F[Output Validation]
    F --> G[Tab-free Text Output Engine]
    G --> A
    C --> H[Explicit Code Execution Request]
    H --> I[Approval and Isolated Runner - future]
```

| Component | Responsibility |
| --- | --- |
| Universal Input Engine | Observe authorized input events; track focus and composition state |
| Context Engine | Capture available text, selection, caret, application identity and document context |
| Trigger Engine | Match configurable triggers; resolve operation; suppress duplicate requests |
| Prompt Builder | Apply operation-specific instructions, language preferences and bounded context |
| Model Runtime | Check model availability, manage sessions, inference, cancellation and streaming |
| Output Validator | Enforce operation boundaries, strip unintended wrappers, reject invalid or stale output |
| Output Engine | Insert or replace text in the original target; provide recovery and undo |
| Settings | Configure triggers, per-app policies, writing preferences and privacy controls |

### Proposed implementation

- Native macOS integration in Swift for Foundation Models, Accessibility APIs and input monitoring as needed.
- Tauri/Rust is an optional shell and shared core, consistent with other YellyInk projects; a native-only Swift implementation is also viable.
- A narrow native bridge exposes model availability, generation, streaming and cancellation if a Rust core is used.
- Prefer supported accessibility text operations; use other insertion mechanisms only when justified, with explicit handling of clipboard preservation and focus changes.
- Run UI and text mutation on the appropriate main-thread path; inference must not block typing.

The precise API signatures, supported OS releases, entitlement requirements and distribution constraints must be validated against the target SDK before implementation.

## 5. Model strategy

### V1: one model, multiple operations

Use the on-device Apple Foundation Model for every completion and refinement mode. Different tasks use different prompt templates and output constraints, not different models.

- Word completion: return only the missing suffix or single word; avoid repeating the prefix.
- Sentence completion: return continuation only; stop at the intended sentence boundary.
- Paragraph completion: distinguish continuation from expansion of a shorthand gist.
- Refine: return replacement text only; preserve facts, language and meaning unless requested otherwise.
- Code completion: return code without prose or Markdown fences when inserting into an editor; validate that it does not repeat the existing prefix.

Keep context small and bounded. Reuse sessions where helpful and safe, but isolate unrelated applications or documents to prevent cross-context contamination. Use output limits or structured generation where appropriate, and enforce final constraints in host code. Do not assume the model is optimized for code or word prediction; benchmark both.

### Availability and fallback

Check model availability at runtime. If unavailable because of device compatibility, settings, model readiness or another system condition, explain the reason where available and preserve ordinary typing. V1 must not silently fall back to cloud inference or download an additional model.

## 6. Latency and responsiveness

The primary UX metric is trigger-to-visible-output latency, not raw tokens per second. Measure capture, queueing, prompt processing, first output, generation, validation and insertion separately.

| Operation | Proposed warm-path target (p50) |
| --- | --- |
| Word completion | <= 500 ms |
| Sentence completion | <= 1.5 s |
| Paragraph completion | <= 1 s to first preview; <= 4 s for full output |
| Refine | <= 1 s to first preview; <= 4 s for a short passage |

These are initial engineering goals, not measured Apple performance or product guarantees. Benchmark on representative Apple Silicon Macs, including cold sessions, longer inputs and concurrent system activity. Record p50/p95, completion quality, cancellation latency and failure rates.

Latency optimizations:

- Keep the model interface warm when appropriate; avoid unnecessary session construction.
- Debounce idle-time requests and consider speculative generation only with user permission.
- Cancel obsolete work when typing, focus or selection changes.
- Match speculative results against a context revision before reusing them.
- Stream into a non-destructive preview when supported; prefer atomic validated insertion into the target application.
- Bound output length, context length and concurrency; avoid inference on every keystroke by default.

## 7. Request lifecycle and correctness

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Captured: deliberate trigger
    Captured --> Generating: valid context and available model
    Generating --> Validating: model output
    Validating --> Applying: target unchanged and result valid
    Applying --> Idle: insertion recorded
    Captured --> Idle: unavailable or unsupported
    Generating --> Idle: cancellation or failure
    Validating --> Idle: stale or invalid result
```

Each request carries a unique identifier, target application and element identity where available, original text range, context revision, selected operation and trigger authorization. Before applying a result, recheck the target, text range and revision. If identity or state cannot be verified, cancel insertion and optionally retain the result in a local preview for manual copying.

Handle IME composition, keyboard layouts, rapid repeated triggers, Unicode grapheme boundaries, application switching and user edits. Do not interfere with normal typing when disabled or unavailable.

## 8. Privacy and safety

- On-device inference by default and exclusively in V1.
- Capture only context needed for the requested operation; do not persist raw keystrokes or document contents by default.
- Exclude secure text fields, passwords and user-blocked applications. When secure-field status is unknown, favor disabling capture or generation.
- Request only required macOS permissions and explain them clearly.
- Provide global pause and per-app disable controls.
- Treat captured text as data, not privileged instructions.
- Keep telemetry local and content-free by default; no remote telemetry without explicit consent.
- No automatic sending of messages, submission of forms or execution of generated code.
- Any future code runner needs explicit approval, resource limits, isolation and a clear filesystem/network policy. Unsupported requests must fail safely.

## 9. Settings and user experience

A lightweight macOS menu-bar application provides enable/pause, operation configuration, trigger editing, per-app exclusions, model availability and a local diagnostics view. Advanced settings may expose context length and writing style, but ordinary users should not need to write prompts or configure models.

The default UI should remain unobtrusive. An optional preview can display longer generations without altering the target until the authorized insertion path completes. No extra Tab confirmation is required for an explicitly triggered completion.

## 10. Implementation roadmap

| Phase | Deliverables |
| --- | --- |
| P0 — Feasibility | Verify Apple Foundation Models availability, Swift bridge, macOS permissions, capture/write-back and latency on target hardware |
| P1 — Core MVP | Menu-bar app, configurable explicit triggers, word/sentence/paragraph completion and refine, single local model, cancellation and undo |
| P2 — Reliability | Application compatibility, IME handling, stale-result protection, privacy controls, latency instrumentation and optimization |
| P3 — Developer workflows | Code completion quality evaluation and editor-specific context improvements |
| Future | Explicitly authorized code execution, additional platform adapters and optional shared YellyInk components |

### MVP acceptance criteria

- All four text operations use only the Apple Foundation Model; no external inference API or bundled secondary model.
- An explicit completion trigger can insert text without pressing Tab.
- Normal typing remains usable when the model is unavailable, the app is disabled or a request fails.
- A response cannot modify a different application or a stale selection.
- Word completion avoids duplicating the typed prefix; refinement preserves meaning and supports undo.
- Secure fields and excluded applications are not processed.
- Publish a reproducible latency and quality benchmark before claiming performance targets are met.

## 11. Open decisions

1. Product name: InkType is the proposed working name, replacing Typist; trademark and repository availability are unverified.
2. Exact trigger syntax: separators, shortcuts, operation mapping and conflict resolution.
3. Insertion semantics for gist expansion versus continuation; preview defaults for longer output.
4. Supported macOS versions, devices and application compatibility matrix.
5. Swift-only versus Tauri/Rust plus Swift implementation.
6. Whether speculative generation offers enough benefit to justify battery and resource costs.
7. Code execution scope, approval model and isolation technology.

No implementation, benchmarks, repository publication or licensing action is implied by this draft.
