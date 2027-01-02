# Repository workspace configuration

Standalone clients can supply `workspace_root` when opening the native
coordination service. The coordinator then uses the selected checkout's
`.idle/workspace/` files as the source of authored configuration. The same
`RepositoryFiles` and `Authority::open_repository` APIs work without VS Code.
The service advertises `workspace_configuration: 1` in its version response.

```text
.idle/workspace/
  workspace.json
  settings.json
  agent-rules.json
  control.json
  hosts.json
  providers.json
  projections/
    review-readiness.json
```

`workspace.json` contains `schema_version: 1`, a stable `id` and a display `name`.
The first local metadata connection creates this manifest, empty controller and
resource definitions, and migrates any existing settings, rules and saved views.
Settings and rules remain absent until authored. Track these files in Git to
share their committed versions and restore them with a clone. A UI save writes
the working tree immediately; it does not stage, commit or push anything.

## File formats

Settings, agent rules and controller configuration are complete JSON objects.
Settings and rules retain their exact text, including unknown fields. Controller
configuration is stored for the runtime owner; reading it never starts an agent.
Host and provider documents contain `hosts` and `providers` arrays respectively:

```json
{
  "hosts": [{"id": "workstation", "name": "Development host", "routes": []}]
}
```

```json
{
  "providers": [{
    "id": "local",
    "name": "Local models",
    "host_id": "workstation",
    "credential_ref": "local-serving",
    "routes": []
  }]
}
```

Omit `host_id` for an external provider. `credential_ref` names host-owned
credentials; never put credential values in these files. Resource declarations
have no owner, permission, runtime or health fields. Native snapshots display
them as unknown/unconnected, with no executable capabilities. Actual authorized
runtime publications take priority over declarations with the same ID. Declared
resources never enter the authority's grant or controller tables.

Declarations and publications share resource revision history. Publishing a
configured resource, changing its definition, or changing access advances its
revision. Expired access can return the declaration without regressing the last
visible publication. Snapshot revisions remain valid conditional-write tokens;
unrelated settings edits do not change resource revisions.

A projection is a separate document with an object-valued definition:

```json
{
  "schema_version": 1,
  "id": "review-readiness",
  "title": "Review readiness",
  "kind": "task",
  "definition": {
    "filters": {"labels": ["review"]},
    "layout": {"group_by": "author"}
  }
}
```

Portable IDs use lowercase ASCII letters, digits, dots, underscores and hyphens,
with no leading dot or reserved Windows device stem. They use their literal
filename. Other IDs or IDs longer than 128 bytes retain their original identity
and use a `~<BLAKE3>.json`
filename, so migration never interprets an ID as a filesystem path. Projection
destinations retain the existing `activity`, `task`, `error`, `triage` and
`need_input` meanings. Definitions are preserved and returned through the
existing saved-view contract; evaluating additional query languages or building
a new projection authoring UI remains with the projection feature owners.
Unknown compatible manifest and projection document fields survive updates.
Identifiers use the authority's existing 256-byte limit and cannot be blank;
display names use its 1024-byte limit and cannot be blank. Control characters
are rejected in both.

The schema bundle is
[`workspace-config-v1.json`](../crates/idle-protocol/schemas/workspace-config-v1.json).
Regenerate it with:

```sh
cargo run -p idle-protocol --features schema --example export_workspace_config_schema -- crates/idle-protocol/schemas/workspace-config-v1.json
```

## Reads, saves and recovery

`workspace_configuration` returns authored definitions, the stable manifest
identity and a content digest covering the observed files. `snapshot` retains
the existing settings/rules/view contracts. Clients continue to submit the same
conditional configuration and view mutations. The native adapter writes their
files and retains request results in private storage.

Before a snapshot, change-feed poll or new mutation, the coordinator rereads the
bounded files. External edits and deletions advance local revisions and generate
the existing domain invalidations. This uses the client's existing subscription
poll, including its one-second idle poll interval; it needs no renderer watcher.
Invalid JSON, merge-conflict markers, duplicate resource IDs, unknown versions,
symlinks and oversized input produce errors without replacing confirmed state.
The adapter reads at most 256 projection files and 4 MiB of authored content;
settings/rules/controller objects have a 256 KiB limit.
Private resource revision history retains at most 4096 authored host IDs and
4096 authored provider IDs per checkout, including removed definitions.

Deleting a settings or rules file leaves it absent on disk and advances its
logical document to an empty `{}` revision. Clean editors adopt that value;
unsaved drafts require conflict review before saving. The original save receipt
remains recoverable and cannot recreate the deleted file. A conditional save
against the reset revision creates the file again. The authored configuration
read still reports the missing file as absent; a snapshot reports no logical
record only when the document has never existed in that local authority.

Native writers share a checkout-specific OS lock, compare the previously read
content, and replace one file atomically. A private journal spans the file write
and saved request result. Restart completes an interrupted write only when the
file still matches the expected or intended content. Divergent edits stop
recovery with a conflict and are never overwritten. Completed retries return
their original result, even when a later edit changed the file. Direct editor
and Git writes do not participate in the native writer lock; as with ordinary
editor saves, independently replacing the same file still requires conflict
resolution.

Existing repository files win over old private configuration. Migration runs
once, retains the private originals and request records, and does not recreate a
deleted definition on restart. A missing or changed manifest after attachment
requires explicit repair/rebinding. Unsupported older definitions stop migration
without deleting the originals.
Migration checks the full seed against the same count and size limits before
writing any authored files, including when resuming an interrupted migration.
Oversized legacy configurations retain their private originals for explicit
export or reorganization; migration never truncates their definitions.

## Checkout and runtime boundaries

The manifest ID travels with clones and worktrees. Existing checkout-local
workspace/repository/chain aliases remain unchanged, preserving recorded history,
drafts and request identities. The new authored identity does not implicitly
join two checkouts, remap a chain or authenticate a runtime.

Each worktree reads its own tracked definitions. A branch checkout reloads
definitions and advances local revisions, even when returning to older content.
It does not roll back controller epochs, grants or live sessions. Future Evo
integration must select an explicit configuration digest for a running controller
and apply changes through that runtime's reload policy.

Private coordination storage continues to hold contributor/device identity,
grants and revocations, controller leases, request receipts, migration recovery
and cached file observations. Account-scoped sharing channels omit
`workspace_root` and retain their existing authority. EditChain continues to hold
recorded work and controller results; runtime state and model authentication stay
with their runtime/credential owners.

## Private member settings

Use the checkout-bound preferences operation to save one member's choices. The
authority derives the key from the authenticated contributor and account, the
canonical worktree, and the branch or detached commit. Advancing a branch keeps
the settings. A different branch has its own document. The workspace authority
already binds the repository and chain.

A read with `{"kind":"read"}` returns null before the first save. This example
creates the private document.

```json
{
  "kind": "save",
  "expected": {"kind": "absent"},
  "value": {
    "schema_version": 1,
    "views": {"mine": {"source": "work", "filter": "assigned", "layout": "list"}},
    "order": ["mine", "all"],
    "hidden": ["all"],
    "selected_view": "mine",
    "groups": {"review": {"types": ["review"]}},
    "profiles": {"editor": {"model": "local"}},
    "automations": {"build": "4"}
  }
}
```

Include client built-ins such as `all` in `order`. On save, the authority combines
ordered IDs with all private and shared view IDs, including definitions omitted
from the order. If this set is populated, at least one ID must remain visible.
The optional `selected_view` must name a visible ID in that set. When hiding
the selection, choose another visible view or clear the selection in the same save.

The client restores the selection after resolving the current definitions and
built-ins. Only the client can distinguish a stale ordered ID from a built-in.
If the selection is missing or unavailable, use the first available visible
view. If an older document or a shared change leaves every available view
hidden, offer a way to show one. Reads preserve the saved choices and revision.

A successful save returns the document and its new decimal-string revision.
Replace the whole document using `"expected":{"kind":"revision","value":"1"}`
for revision one. On conflict, read again and reconcile before saving. After
a lost reply to `save`, read back the current document before deciding whether
to retry. For [durable retries](coordination.md#reviewed-changes-and-retries),
use `save_reviewed` with a unique request ID and a first-receipt deadline.
An older authority store opens with no private documents.

Only stable IDs and selection criteria belong here. Keep credential values
and local account bindings in the credential adapter. A stored definition
grants no access. Resolve each supplied source and check current permissions
when a view opens. If a source is missing, mark the definition for repair.
The shared repository snapshot and authored files omit private settings.
