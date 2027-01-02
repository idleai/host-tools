# Workspace sign-in adapters

A host can use OIDC, SAML or another SSO provider with the existing workspace
writer. The local process owner starts the service once. A second member
uses a [connection](../crates/idle-coordination/src/service/identity.rs) to
that service. The caller never supplies owner settings, a principal, provider
claims or credentials in a workspace command.

Read the [STRIDE review and deployment checks](identity-stride.md) before
enabling a provider. This interface runs inside the trusted host. It does
not implement a login endpoint or a protocol verifier.

## Connect a provider

1. Configure a trusted `Provider` in the embedding host. Set the protocol,
   exact issuer, stable realm and expected audience. Keep
   the configuration outside the checkout. Provider selection comes from
   the authenticated connection.
2. Implement `IdentityProvider` for the connection. Use an established
   authentication library to process sign-in and callbacks. Supply a current
   `VerifiedSubject` only after verification. Its `provider` carries the
   verified protocol, issuer, trusted tenant context and selected audience.
   Derive those values from the verified session independently of the
   expected registration. Recheck logout and expiry on every lookup.
   Keep network work outside the single writer.
3. Use `Provider::identity` for directory invitations and account links.
   It produces the same versioned issuer namespace for that protocol, issuer
   and realm. Changing any one creates a different namespace. Audience is
   checked separately so the existing account keys stay stable. Use distinct
   realms for clients with separate subject namespaces. The exact
   subject remains case-sensitive. Plan an explicit directory migration
   before changing a provider registration.
4. Implement `ContributorDirectory::resolve` using host-managed links from
   the workspace and qualified identity to one stable contributor ID. Allow
   a verified, pending recipient to resolve an ID before membership starts.
   Reject ambiguous links. Linking two provider identities to one contributor
   requires an explicit directory decision. Never link by display name or
   email address.
5. Implement `AuditSink` with a bounded, nonblocking handoff. Timestamp each
   event, protect the stored workspace and contributor IDs, monitor delivery
   and set retention limits. The callback must never panic.
6. Call `Connection::call` with the active service. An invited recipient
   can accept before binding. The authority then checks membership and
   roles for bound operations. It owns role changes, revocation and separate
   resource grants. The adapter supplies no roles or runtime identity.

| Protocol | Verified identity supplied by the adapter |
| --- | --- |
| `Protocol::Oidc` | Exact HTTPS issuer, selected client ID and verified stable subject for this client and tenant. |
| `Protocol::Saml` | Exact identity provider entity ID, service provider audience and a persistent subject qualified for the service provider. Verify the recipient separately and reject transient names. |
| `Protocol::Other(name)` | Stable adapter name, trusted issuer and immutable subject in its configured realm. |

The integration expects the provider library to enforce signatures, intended
audience or recipient, time limits and request correlation before returning
a subject. Its deadline is an exclusive Unix timestamp in milliseconds.
The authority checks its clock before and after directory lookup. It repeats
the identity and directory checks after asynchronous checkout resolution
and before returning a location. A failed provider check never falls
back to the local owner. Provider-specific metadata, discovery, interactive
login, secret storage, logout and external invitation delivery remain with
the embedding application.

## Dispatch

```rust
let caller = Connection::new(&session, &accounts, &audit);
let reply = caller.call(&mut service, command).await?;
```

Use the same connection for a [read-only source](collection.md) through
`idle_host::workspace::Caller::Member`. Supply a host policy that checks
the requested action against the current provider account and allowed
locations and event types. Local owners use `Caller::Local` with the same
policy requirement. Both paths validate the original binding before
admission. Membership never implies an execution grant.

The member audit event covers dispatch. For source intake that means
validation of the binding. Record the host policy decision and collector
result separately. A returned receipt can represent an earlier write.
Use the receipt to determine committed state.

[Integration tests](../crates/idle-host/src/tests/workspace/federation.rs)
use deterministic providers. They exercise the recipient path, overlapping
subject names, role edits, retries and expiry. A deployment must separately
verify its provider library and directory against its actual tenant.
