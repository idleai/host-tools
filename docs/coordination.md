# Native repository coordination

`idle-coordination` is a Rust library and executable that runs without Node,
app-core, VS Code or a managed backend. EditChain handles peer-v5 authentication,
device membership and durable record/blob replication. The coordinator manages
repository metadata, consent, relay connections, retries and discovery.

## Authority and authentication

One `Authority` owns a repository's metadata, settings/rules, view definitions,
memberships, resource grants and controller lease. `FilePersistence` locks its
private directory and commits through atomic, synchronized compare-and-swap.
Injected `Persistence` adapters must provide the same guarantees.

All collaborators' metadata operations must reach this single writer; history
replication neither copies authority state nor elects controllers. Embedding
hosts authenticate each `Principal` outside request JSON. The native stdin
service binds the process owner's principal at startup and opens no network
listener. Socket or remote adapters supply authentication and connection isolation.

`Request<Mutation>` carries the contributor, workspace, immutable request key,
deadline and optional control fence. Writes require `Absent` or the exact current
revision. Settings and agent rules have separate revisions and preserve unknown
JSON fields. Saved views contain definitions; their results are derived elsewhere.

Successful writes and domain refusals retain their original results. Reusing a
key with different content is a conflict. Requests expire within 24 hours, with
at most 4,096 retained outcomes and 16 MiB of saved state. Capacity refusals leave
existing state and retries available. A storage failure may have committed:
reopen the faulted authority and use `request_status` with the original key.

Membership permits metadata participation; host execution, session input and
provider use require separate grants. Revoking membership overrides those grants.
Snapshots filter resources for the current contributor. Recovery keeps 256
ordered invalidations; membership/grant changes or missing history require a new
snapshot. Peer activity is attributed to the authenticated contributor, limited
to the repository and visible hosts, and expires within 120 seconds.

Controller leases check the authenticated runtime, host, Control session and
grants. Epochs increase durably; leases last at most 60 seconds. Validation time
never moves backward within an open authority. Restart retires the lease while
retaining its epoch. Call `validate_control` immediately before using a fence.

## Native process

For a library consumer, add a path dependency on
`../host-tools/crates/idle-coordination`. Cargo applies patches only from the
consuming workspace root: copy both `[patch]` tables from this repository's
[Cargo.toml](../Cargo.toml), adjusting the compatibility crate's path to
`../host-tools/crates/idle-ssh-buffer-compat`. Keep their exact Git revisions and
commit the resulting lockfile. Instantiate `Authority` and `PeerCoordinator`
directly, or construct a `Service` with your authenticated principal and adapters.

Build from this checkout; Cargo resolves the released EditChain packages:

```sh
cargo build --locked -p idle-coordination --bin idle-coordination
```

The executable requires the platform's OpenSSL and system TLS libraries. It embeds
the engine worker; `--peer-worker` also exposes EditChain's existing worker IPC.
Node is needed only for development interoperability tests.

Create a trusted local configuration, replacing paths and stable IDs:

```json
{
  "state_directory": "/home/alice/.local/state/idle/repository",
  "chain_directory": "/home/alice/project/.editchain",
  "device_directory": "/home/alice/.local/share/idle/device",
  "workspace": {
    "id": "workspace-project",
    "chain": "chain-project",
    "name": "Project",
    "mode": {
      "kind": "standalone",
      "repository": {
        "id": "repository-project",
        "name": "Project",
        "remote": "https://github.com/example/project"
      }
    }
  },
  "contributor": {
    "contributor_id": "alice",
    "authenticated_as": { "issuer": "local-process", "subject": "alice" }
  },
  "runtime": null,
  "credential_variable": "IDLE_TUNNELS_GITHUB_TOKEN",
  "host_credentials": false,
  "discovery_repository": null,
  "resume_sharing": false
}
```

Existing Unix state directories must have owner-only permissions. Preserve the
state, chain and device directories and their IDs across restarts and adoption;
startup checks the saved workspace/chain/repository binding. `resume_sharing`
resumes retained approvals but leaves a completed Stop disabled.

Run `idle-coordination --config /absolute/path/service.json` with pipes connected
to your native client. Hosting reads the named credential variable for each
management request; guest connections use only their invitation grant. Embedding
hosts can implement `Credentials::renew`. The executable cannot renew guest grants
itself, so an expired connection needs a fresh invitation.

Editor hosts can set `host_credentials: true` and call `serve_configuration`.
The native service then requests fresh authorization on its private process pipe,
including during startup cleanup, command execution and background renewal:

```json
{"kind":"credential","data":{"id":"1","purpose":"management"}}
```

The host replies on stdin with the same ID and a token, or `null` for denial:

```json
{"kind":"credential","data":{"id":"1","token":null}}
```

The two purposes are `management` and `discovery`; the host selects and rechecks
the required account and permissions separately. Tokens are limited to 64 KiB;
at most eight callbacks can be pending, with a twenty-second deadline. EOF and
cancellation retire their slots. Hosts must service these callbacks while waiting
for ordinary responses. The standard `service::Client` is for connections using
injected or environment credentials; an editor provides the multiplexed host
adapter. Tokens stay out of configuration files, process arguments and status.

## Framed API

`service::Client<R, W>` works with asynchronous pipes or authenticated socket
halves. `service::serve` is available to embedding hosts. Each frame is a four-byte
big-endian unsigned byte length followed by UTF-8 JSON, limited to 16 MiB. The
service accepts up to eight outstanding calls and serializes their execution.
`timeout_ms` bounds client request writes and gives the server a cooperative
execution budget of 1 to 60,000 milliseconds. Cancellation includes queued calls;
the client allows fifteen seconds to send cancellation and receive cleanup results.
An interrupted write invalidates the client connection.

The JSON payload of a version query is:

```json
{
  "kind": "call",
  "data": {
    "version": 1,
    "id": "query-1",
    "timeout_ms": 30000,
    "command": { "kind": "versions" }
  }
}
```

Responses have `version`, the original `id`, and `result: {"Ok": value}` or
`result: {"Err": "fixed_error_code"}`. Cancel a call with
`{"kind":"cancel","data":"query-1"}`. It has no separate response: wait for
the original call's outcome after cleanup. A mutation's durable request key is
independent of this connection-local ID. EOF, Ctrl-C and SIGTERM suspend sharing,
drain transports/workers and preserve consent. Use `stop` for durable shutdown
and deletion of owned relays. On a broken pipe, reopen and reconcile mutations
through their original keys.

| Command kinds | Payload / result |
| --- | --- |
| `snapshot`, `catch_up`, `request_status` | Authorized state, invalidations or original outcome. Catch-up takes `{after, limit}`. |
| `mutate` | `Request<Mutation>` to `Response<MutationResult>`; inspect its typed domain result as well as the service result. |
| `check_access`, `validate_control` | Exact resource scope or controller fence; current authorization only. |
| `presence`, `publish_presence`, `remove_presence` | Fresh entries, one attributed entry, or its connection ID. |
| `sharing_status`, `join_request` | Credential-free state or an encoded device join request. |
| `inspect_request`, `inspect_invitation` | Validate encoded text before presenting approval. Invitation results remain private. |
| `sharing_scope`, `devices` | Read the existing outgoing boundary and approved devices. |
| `import_sharing`, `import_cleanup`, `cleanup` | Import a prior private session, retain cleanup markers, or retry pending owned-resource deletion. |
| `host` | `{request, scope}` to a private encoded invitation. |
| `join` | `{invitation, scope}`; explicitly accept the invitation for this device. |
| `scope` | `"keep"`, `"all"` or `"from_now"`; drain workers before changing consent. |
| `resume`, `reconnect`, `suspend`, `stop`, `revoke` | Existing approval lifecycle; revoke takes an exact device fingerprint. |
| `configure_directory`, `discover` | Select an explicitly approved `owner/repository` (or `null` to disable), then refresh it. |
| `prepare_adoption`, `pending_adoption`, `finish_adoption` | Freeze for a named destination, inspect the package, or reconcile through an injected managed adapter. |

See [Command](../crates/idle-coordination/src/service/mod.rs), the
[repository schema](../crates/idle-protocol/schemas/standalone-v1.json) and
[configuration fixture](../crates/idle-protocol/tests/fixtures/configuration_write.json).
Invitations and successful host responses contain bearer grants; store them
privately. Debug output redacts tokens and service response payloads.

## Sharing and discovery

`PeerOptions` injects relay, credentials, persistence and clock adapters.
`DevTunnels` uses Microsoft's SDK directly. The bridge keeps reads moving during
blocked writes, bounds buffered output and allows at most eight active edges.
It enforces authentication deadlines, backs off transient failures with jitter,
and collapses duplicate routes by authenticated device identity. Shared
`idle-history` status reaches Live after durable inventory checks and reports
record/blob progress.

Invitation parsing preserves `editchain:` base64url version-one fields and
camelCase saved-state fields. It checks certificate fingerprints, the addressed
guest, expiration and Microsoft relay endpoints before enrollment. `keep`
retains an active scope exactly, including legacy exclusions; reconnect never
reselects a cutoff. `from_now` uses the engine's durable arrival boundary, not a
timestamp-only filter. Changes drain old workers first. Revocation drains known
connections and the engine rechecks approvals on every native turn.

Token renewal can only retain the same space, host certificate, guest, tunnel
and cluster. Host route and keys may rotate within that approved tunnel. Expired
tokens cannot trigger account-level guest access. Hosts renew their management
session before expiry and unregister old relay endpoints before reconnecting.
Version or authorization failures stop retrying; transient failures back off.

Cloud creation records an owner marker before contacting the service. Cleanup
verifies the exact resource and marker before deletion. Stop drains connections
even if its journal fails, and clears saved sharing only after recording the stop.
Failed deletion is retried on reopen; suspension retains the relay for resumption.
Uncertain creates remain recorded through the expiry window. Cleanup failures are
reported; a crash may leave a relay until restart or server-side expiration.

A host migration passes version-one saved sharing over the private pipe with
`import_sharing`. The coordinator checks the existing engine identity, approved
devices and exact active scope before persisting it. Import itself leaves sharing
disabled. A durable receipt makes retries idempotent even after revocation or
Stop, so a lost acknowledgement cannot restore older grants. The previous host
removes its copy only after acknowledgement. `import_cleanup` durably transfers
validated resource markers; a retained host is excluded from cleanup even before
its marker has an exact resource locator. Ambiguous marker lookup is refused.

`sharing_status` includes native connection IDs, durable-change counters and the
last configured directory outcome. These public fields support host status views
without exposing invitations or credentials. A suspended owner performs no new
directory reads.

Optional `discovery_repository` uses GitHub Actions repository variables, with
suitable GitHub permissions, refreshed every minute. Protocol-3 `EDITCHAIN_PEER_`
entries contain no token and refresh only approved routes within the same tunnel
and cluster. Discovery cannot enroll devices, change consent or renew grants.

## Managed adoption and f15/f17

Preparation suspends peers, freezes mutations, retires the controller lease and
advances its epoch. Transfer preserves workspace/repository/chain/session IDs,
metadata revisions, grants, views and request outcomes. The consent summary
records scope and approved certificates; the complete scope ledger and exclusions
must stay in the same engine directory. Adoption preserves absent or inactive
consent and never creates a sharing approval.

`ManagedAdoption::import` must authenticate the destination, import atomically,
deduplicate the transfer ID and refuse conflicting identity bindings. The
acknowledgement must match the exact package hash, destination, workspace and
chain, retaining at least the transferred epoch. Lost acknowledgements retry the
same frozen package after restart. A bad acknowledgement leaves it frozen.
Completed adoption reopens as managed and leaves local mutations disabled.
Embedding hosts supply the managed adapter and credentials; the standalone
executable has neither.

The f15/f17 integration binds Evo's authenticated runtime, rechecks `check_access`
and `validate_control` at execution, and keeps resource grants separate. It must
preserve input request identity and report acceptance/order/completion from Evo.
Runtime execution, sandbox policy and live Evo integration remain in f15/f17.

## Coordinated upgrades

| Boundary | Current version / source |
| --- | --- |
| Repository requests and additive schema | API `"1"` |
| Native service framing | 1 |
| Invitations and saved sharing | 1, unchanged TypeScript shapes |
| Public discovery / TypeScript outer protocol | 3 |
| EditChain peer protocol | 5 |
| Managed transfer | 1 |
| Microsoft Dev Tunnels | `bb2a7dbdc56312b01b86be6eb8ce9cda7bb932a2` |
| Microsoft SSH fork | `0bced23016d869dc847b25840268896fd0969b69` |

Query `versions` before opening sharing. Unknown versions fail closed. Preserve
existing invitation, saved-state and engine scope encodings; a future incompatible
change requires coordinated Rust/TypeScript rollout and explicit migration, never
deleting saved consent to reconnect. Regenerate schemas and review fixture changes
with every public contract change.

The root Cargo patches follow Microsoft's OpenSSL SSH fork. The fork's old secret
buffer is replaced by the small private [compatibility crate](../crates/idle-ssh-buffer-compat/README.md),
which delegates allocation, checked growth and zeroization to fixed upstream
`russh-cryptovec` 0.60.3. The fork still has the older SSH-agent framing path
described by RUSTSEC-2026-0154; these adapters never open agent sockets or expose
agent forwarding. They also use uncompressed SSH channels. Do not enable those
paths without updating the fork to include the upstream fixes. No advisory is ignored.
The SDK's repository MIT license is recorded by a content-hashed clarification.

Upgrade SDK, SSH fork, compatibility wrapper and lockfile together. Review host
key verification, endpoint cleanup and connection backpressure; then run the
whole check and live smoke below. CI uses the same lint entrypoint and pinned
EditChain worker checkout as local checks.

## Verification

`./scripts/lint.sh` runs repository quality gates, protocol fixture/schema tests,
Rust peer replication with blobs and live appends, TypeScript interoperation,
scope/revocation/renewal/cancellation cases, authority retries and fencing,
native process restart, and managed handoff with a lost acknowledgement. The
managed tests use a deterministic injected adapter; they do not claim a deployed
managed service accepted a transfer.

`./scripts/check.sh` adds builds, existing collector/package smoke checks and all
18 pinned SDK unit tests via `scripts/check-tunnels.py`. The SDK's Ed25519 test
requires its optional `rs-crypto` feature, enabled only in a temporary test build;
the shipped dependency graph uses OpenSSL. No SDK tests are removed or skipped.

The optional live test creates temporary private Microsoft relays, checks native
authentication/inventory, reconnects with a changed route, restarts the guest
service, and deletes owned relays:

```sh
cargo build --locked -p idle-coordination --bin idle-coordination
python3 scripts/smoke-tunnels.py --github-auth
```

Alternatively set `IDLE_TUNNELS_GITHUB_TOKEN` privately and omit `--github-auth`.
The script never prints the token or invitation. If deletion fails it retains
private recovery state and reports its path; reopen that configuration and issue
`stop` to finish cleanup. The live test checks the Microsoft transport; durable
record/blob replication is separately tested through injected transports against
real Rust and TypeScript engine workers.

## Workspace invitations

For a recipient or a second signed-in member use the
[identity adapter](identity.md) on the same running service. Opening a second
native configuration with the recipient as the bootstrap owner is refused.

The checkout-bound `roster` operation uses the authenticated connection.
Owner and Admin may list the private roster, add resolved directory members,
invite verified subjects, resend, withdraw, change roles and remove members.
The Owner record is protected. Viewer and Editor (wire role `member`) cannot
manage access. Workspace membership alone grants no execution, session input
or history transfer. The older owner-only membership write remains available.

Submit one confirmed recipient per operation. Use the identity provider to
resolve addresses to immutable subjects before submitting. The host never
matches an address or display name to an authenticated account. These are
example operation payloads within a bound request.

```json
{"kind":"roster","data":{"kind":"manage","data":{"kind":"invite","invitation_id":"i1","invitee":{"kind":"external","value":{"issuer":"directory","subject":"person42"}},"role":"member","expires_at":"1893456000000"}}}
```

```json
{"kind":"roster","data":{"kind":"resend","data":{"invitation_id":"i1","expected_revision":"1"}}}
```

An invitation starts at revision "1". Resend advances its revision and
retains its ID, recipient, role and deadline. A delivery adapter sends the
confirmed result. The local authority itself does not send email. After a
lost reply or stale edit, read `{"kind":"roster","data":{"kind":"snapshot"}}`
and reconcile the returned memberships and invitations before retrying.
A new recipient uses this separate service command on an authenticated
connection to the intended workspace.

```json
{"kind":"accept_workspace_invitation","data":{"workspace":"workspace","invitation_id":"i1","expected_revision":"2"}}
```

Only the matching recipient may accept. Acceptance and membership creation
commit together. Withdrawal or expiry prevents acceptance. The private store
loads older state with an empty invitation list. Revocation retains historical
actor IDs and prevents reactivating old grants by adding the same ID again.

## Checkout contract v1

On a private repository connection, check the `checkout` field of `versions`.
The native service and daemon command dispatcher accept this selection.

```json
{"kind":"bind_workspace","data":{"window":"left","version":1}}
```

Use a different window name for each open window. Select again on branch,
location or account change, including a return to an earlier location.
The authenticated connection supplies the account. The host resolves the
canonical Git root, branch or detached commit, logical workspace, authored
manifest, repository, chain, member revision and configuration digest.
The window generation changes on every selection. An unborn branch has
a branch name and a null head. Missing or invalid checkouts fail closed.

Send `{"kind":"bound","data":{"binding":B,"operation":O}}` with the complete
returned object in place of B. The [wire fixture](../crates/idle-protocol/tests/fixtures/checkout_request.json)
contains a complete example of the data field. The result echoes the submitted
binding beside `result`. Keep this private object out of history and logs.
Compare the full stamp against the originating window before displaying a
reply. For asynchronous file, profile and activity reads, hold the original
stamp and send the validate operation on completion. Drop mismatches even
if the window has since returned to the same commit. Invalidate the previous
selection locally before dispatching a new one. Once the host observes a
different branch or commit it retires the earlier bindings for that checkout,
including when the new manifest is unavailable. Other worktrees keep their
own selections. Both readers use the bounded Git runner in idle-host-io.

See the [typed response](../crates/idle-protocol/schemas/checkout-reply-v1.json)
and [private settings reply](../crates/idle-protocol/tests/fixtures/checkout_reply.json).

| Operation | Data and result |
| --- | --- |
| validate | No data. Success returns null for a current binding. |
| snapshot | Returns the authorized repository snapshot. |
| configuration | Returns the tracked definitions and their digest. |
| mutate | Existing conditional request. Preserve the original request key and use request_status to reconcile an uncertain result. |
| preferences | [Private member settings](workspace-config.md). |
| roster | Reviewed membership operation described above. |
| locate | Short branch name. Returns the canonical occupied worktree or null when the branch is available and the checkout clean. Does not run a checkout. |
| close | Release the current selection. |

A changed checkout or replaced selection returns conflict. An inactive member
cannot bind. On conflict reload the current checkout and reconcile the saved
revision before submitting a new edit. Unsupported checkout versions return
version. There are at most 256 concurrent selections per authority. Restart
requires fresh selections, while committed settings and invitations persist.

The existing service framing and legacy commands remain available to older
clients. Clients using this contract must keep checkout-dependent calls bound.
Window stamps grant no resource or source access. The collector uses its
own [source identity and registration revision](collection.md) over a trusted
host channel. Session registration and grants use the same bound mutation
envelope as shared settings.

### Workspace and revision fields for consumers

The [checkout request schema](../crates/idle-protocol/schemas/checkout-v1.json)
and [request fixture](../crates/idle-protocol/tests/fixtures/checkout_request.json)
define version 1. Keep the whole original binding, including optional fields.
Do not reconstruct a binding from a new selection to present an old response.

| Consumer | Identity and precondition |
| --- | --- |
| Every window | Match `window` and `generation`, `workspace`, `manifest`, `repository`, `chain`, `worktree`, `branch` and `head`. Check the entire `contributor`, `membership_revision` and `configuration_revision`. |
| [Preferences and shared settings](workspace-config.md) | Save against the document's own revision with `expected` set to absent or the reviewed revision. The checkout configuration digest cannot replace a document revision. |
| [Grants](../crates/idle-protocol/src/v1/grants.rs) | Issue a fresh `grant_id` with explicit grantee and scope. Revocation requires the grant's `expected_revision`. Recheck membership and resource permission before use. |
| [Session registration](../crates/idle-protocol/src/v1/standalone.rs) | Use the bound session mutation with the original request context, session ID and session record's `expected` condition. Registration does not establish runtime control. |
| [Collectors](collection.md) | The host derives workspace, chain, account and membership revision from the verified binding. Supply the registration's `source_id` and numeric `expected` revision. Intake checks `after` against the saved cursor before advancing to `cursor`. |

Protocol revisions are canonical decimal strings. The collector uses its own
numeric registration revision. Never compare revisions across these scopes.
A stale write requires reloading the affected record before the next edit.

For delayed reads the [native helper](../crates/idle-host/src/workspace.rs)
`Caller::complete_read` takes the current destination selection separately
from the original `BoundReply`. It checks the complete stamp and revalidates
against the writer before releasing the payload. The UI must recheck that
its selection is still current after the await. The
[interleaving tests](../crates/idle-host/src/tests/workspace/interleaving.rs)
cover a branch change, detached HEAD, a second live worktree, a return to
the original branch and a different member using the same window name.

### Schema generation

The host owns these contracts in idle-protocol and idle-coordination. No new
package is required. Regenerate the checked-in schema from the repository root.

```sh
cargo run --locked -p idle-protocol --features schema --example export_standalone_schema -- crates/idle-protocol/schemas/standalone-v1.json crates/idle-protocol/schemas/checkout-v1.json crates/idle-protocol/schemas/checkout-reply-v1.json
cargo test --locked -p idle-host --lib two_windows
```

## Reviewed changes and retries

When `versions` advertises `reviewed_roster: 1`, use the reviewed form for
each confirmed recipient. This example changes a pending invitation to
Editor. It keeps the same invitation ID and deadline, advances the invitation
revision and leaves the recipient pending. The caller supplies an actual
request deadline within the next 24 hours in place of the example number.

```json
{"kind":"roster","data":{"kind":"reviewed","data":{"request_id":"role-27","expires_at":"1798848000000","change":{"kind":"change_invitation_role","data":{"invitation_id":"i1","expected_revision":"1","role":"member"}}}}}
```

The change can also contain the existing `add`, `manage` or `resend` payload.
The authenticated recipient can submit the following top-level command to
accept the revised invitation without opening a second authority.

```json
{"kind":"accept_reviewed_invitation","data":{"workspace":"workspace","invitation_id":"i1","expected_revision":"2","request_id":"accept-27","expires_at":"1798848000000"}}
```

When `reviewed_preferences: 1` is advertised, replace `save` with
`save_reviewed` and add `request_id` and `expires_at` beside `expected`.
Keep all fields unchanged when replaying. Reviewed changes share the
workspace mutation key space and 4,096-result limit. The authority checks
current rights before returning an earlier result. A different account,
checkout, operation, payload or deadline under a retained key conflicts.
After a lost reply, submit the same reviewed operation under the original
account and checkout. If that context is gone, reload the current state
before deciding on another change. Older unkeyed writes require readback.
