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

### Trusted workspace host

The [host adapter](../crates/idle-host/src/workspace.rs) exposes
`Caller::source` for the local owner and [authenticated members](identity.md).
It checks the selection with the same running workspace writer and takes
the chain directory from that service. The embedding host supplies a
permission check for the provider account and action on every call.

Use `idle_history_collector::sources::Sources::execute_versioned` for a
`VersionedRequest`. Pass the chain path selected by the authority and a fresh
`SourceContext` separately. The host authenticates the connection, revalidates
the original checkout binding and checks the provider account and requested
scope on **every** call, including retries, lookup, samples and delayed intake.
Hold the authority through the call so a membership change cannot race a
write. The collector cannot authenticate a cached binding. In-process callers
with an already decoded `SourceRequest` can use `Sources::execute_verified`
under the same checks.

The version 1 command and its successful `VersionedReply` have these shapes.

```json
{"version":1,"request":{"kind":"connect","provider":"github","account_ref":"work","locations":["a","b"],"event_types":["issue"]}}
```

```json
{"version":1,"reply":{"source_id":"aed0b6fde1266611675ed6e47a0f513f07b61a4e87861ad7f3bde385cfdc7194","revision":1,"status":"connected","cursor":null,"automatic":null,"registration":{"provider":"github","account_ref":"work","locations":["a","b"],"event_types":["issue"]}}}
```

Unknown request versions return `SourceError::UnsupportedVersion` before
storage access. The v1 reply decoder rejects other versions. A contended
registration lock returns `SourceError::Busy` immediately. Retry under freshly
verified authority with the original source revision and checkpoint.

Verified connect can create missing chain storage. Private metadata in
`CHAIN/sources-v2-*` binds the ID to the logical workspace, chain, contributor,
issuer, immutable account subject, provider and account alias. A different
checkout or window using the same chain storage can recover the registration.
Another owner gets `NotFound` even with the exact ID. No account credentials
belong in the alias, request, or event history. A registration grants no
execution rights. The built-in archive scanner uses its own binding.

### Recover a lost reply

Retrying an identical connect returns the current state, including a pause or
disconnection. A different scope returns `ScopeConflict`. Recover the ID and
current scope by provider and alias even after a scope change.

```json
{"version":1,"request":{"kind":"lookup","provider":"github","account_ref":"work"}}
```

Neither operation changes scope, resumes intake, advances the checkpoint or
reissues an automatic candidate. With the ID, `status` also returns current
state even if `expected` is stale.

### Membership and source changes

The approved membership revision is stored with the registration. A newer
revision for the same owner blocks live intake, samples, connect retries and
ordinary edits with `MembershipConflict`. Lookup and status show
`review_required` for an active or paused registration. The current owner can
disconnect it or explicitly confirm the retained scope.

```json
{"version":1,"request":{"kind":"reaffirm","source_id":"SOURCE","expected":1,"locations":["a","b"],"event_types":["issue"]}}
```

Reaffirm requires the exact current lists, preserves the ID and cursor, and
advances the registration revision. It leaves collection paused until
`resume`. A disconnected registration stays disconnected until an explicit
`reconnect` with reviewed scope. Earlier membership revisions cannot undo a
new approval or disconnection.

Start collection with the confirmed registration revision and send that same
revision at admission. A changed revision returns `RevisionConflict`. A
removed location or event type returns `OutOfScope` under the new revision.

```json
{"version":1,"request":{"kind":"intake","source_id":"SOURCE","expected":1,"after":null,"cursor":"c1","event":{"native_id":"123","revision":"v1","event_ms":100,"event_type":"issue","location":"a","payload":"original text"}}}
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

### Legacy private collector channel

The existing framed process and `Sources::open` retain checkout-bound
`CHAIN/sources-v1-*` registrations. The frame carries an unversioned command
in `body` and returns `body.Ok` or `body.Err`. Matching connect retries and
lookup work within this namespace. The channel cannot open verified
registrations or supply authority fields. There is no automatic migration.
Review and connect separately through the workspace host.

```json
{"id":1,"body":{"kind":"connect","provider":"github","account_ref":"work","locations":["org/repo"],"event_types":["issue"]}}
```
