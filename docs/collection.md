# Native collection

The collector library and executable share source discovery, workspace selection,
32-source batches, durable source cursors, Git reconciliation and history-change
monitoring. A host supplies an explicit binding containing absolute `workspace`,
`chain`, `sessions` and `helper` paths. The helper is an installed Codex exporter.

## Library

Construct `Collector::new(binding)` and call `scan(Mode::Import)`. Continue while
`Update.pending` is true, then wait before the next scan. `Mode::Observe` skips
provider sources while retaining history notifications and Git-link refreshes.

Source stamps advance only after the complete bounded import succeeds. Pending
batches retain their original stamps, so an append during capture is revisited.
Failed sources remain retryable; a source removed before retry does not block
other collection. Title updates revisit all sources across bounded batches.
Discovery handles linked worktrees, nested and bare repositories and ignores
source-directory symlinks.

The existing `poll(&Poll)` API remains available to hosts that explicitly supply
source paths. An empty poll observes editor/peer writes and late blobs even when
a provider import fails. The importer validates the projected workspace before
committing source data.

## Framed service

Pass one binding JSON argument to `idle-history-collector`. Requests and replies
use a four-byte little-endian length followed by JSON. Each request has an `id`
and `body`; its response repeats the ID and returns `Ok(Update)` or `Err(String)`.

The new discovery request is `{"id":1,"body":{"scan":"import"}}`; use
`"observe"` to pause source import. The existing explicit request shape remains
`{"id":2,"body":{"paths":[],"git_changed":false}}`.

The service exits when its input closes. The VS Code adapter owns its timer,
trust checks, settings and request cancellation; it sends scan requests and
forwards bound history invalidations. It contains no duplicate source-discovery
or source-checkpoint algorithm.

## Standalone process

Run `idle-history-collector --watch BINDING_JSON` to collect without a UI host.
The binding has the same four paths. The process discovers sources and polls
history once per second, draining pending batches immediately. It writes JSONL
updates and errors to stdout. An import failure still permits unrelated history
notifications and is retried on the next tick. SIGINT/SIGTERM request shutdown;
committed operations and cursors remain available after restart.

The process runs in the foreground so a caller or OS supervisor owns its
lifetime. It requires no VS Code or Node runtime. Node is used only by repository
checks and the separate TypeScript peer coordinator. Local socket routing and
the full Evo coordination service remain separate work.

## Ownership and source contract

Automatic import holds an OS file lock at `CHAIN/collector.lock` after a chain
exists or source work begins. A second automatic collector reports that another
collector owns the chain and can still observe its history. Pausing import or
dropping the collector releases ownership. Manual imports, editor capture and
replication continue using the engine's serialized durable writes.

The lock file is retained on disk; the OS lock determines ownership. It is not a
PID file and needs no stale-file deletion after process failure.

Active sources retain the append-log contract: replacement, truncation and
same-size changes trigger recapture. A larger in-place rewrite is validated on
restart. Source records, record identities and archive formats are unchanged by
the package move.

## Read-only adapter contract v1

On a private collector channel the trusted host may supply a reviewed source
registration. The host verifies the caller and account before connecting it.
Never pass credentials or raw contact lists. The built-in archive scanner uses
its existing binding independently. A registration creates no execution grants.

```json
{"id":1,"body":{"kind":"connect","provider":"github","account_ref":"work","locations":["org/repo"],"event_types":["issue"]}}
```

The successful reply carries `body.Ok` with `source_id`, `revision`, `status`,
`registration`, `cursor` and `automatic`. Keep the returned ID for the canonical
checkout, provider and account. Substitute it for SOURCE below. The adapter
reads the source revision before starting collection and sends that revision
unchanged at admission. The host serializes scope edits and final admission.

```json
{"id":2,"body":{"kind":"intake","source_id":"SOURCE","expected":1,"after":null,"cursor":"c1","event":{"native_id":"123","revision":"v1","event_ms":100,"event_type":"issue","location":"org/repo","payload":"original text"}}}
```

The cursor must match `after`. Retry from the last acknowledged position after
an interruption. The collector records first arrival independently of event
time and appends the original to EditChain before advancing the checkpoint.
A duplicate produces no automatic candidate. Changed contents require a new
native revision. For a labeled sample use `test` without `after` or `cursor`.
Only a fresh live observation returns an operation ID in `automatic`. Treat it
as an input to policy evaluation. A sample never advances a live checkpoint.

For lifecycle changes send `kind`, `source_id` and `expected`. Each successful
change advances the registration revision. Use `pause`, `resume`, `scope`,
`disconnect` or `reconnect`. Scope replacement and explicit reconnection both
require new nonempty `locations` and `event_types`. Disconnection retains the
checkpoint and past records. A stale resume cannot reactivate it. Read
`status` with the last expected revision to refresh without mutating state.
Unsupported actions, stale changes, out-of-scope events and unknown fields
are refused. Existing chains acquire private source metadata on first use.
