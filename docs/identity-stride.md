# STRIDE review for workspace sign-in

**Decision** — The in-process member interface is ready for adapter integration.
Keep live sign-in disabled until the embedding host passes the deployment checks
below. The library has no browser callback, token parser or SAML endpoint.

## Trust boundaries

1. An external identity provider authenticates a person. A trusted host library
   validates the protocol response and owns session state. Only a current,
   verified identity crosses into [the member adapter](../crates/idle-coordination/src/service/identity.rs).
   The adapter trusts this code, its configuration and its clock.
2. The adapter checks the registered protocol, issuer, realm and audience.
   The host directory maps the qualified subject in this workspace to one
   contributor. A pending recipient can accept an invitation. Other member
   operations require the authority's checkout and role checks.
3. Window input supplies a command and a correlation stamp. The running writer
   owns membership, repository state, private preferences and receipts.
   [Source intake](../crates/idle-host/src/workspace.rs) also requires a
   host decision for the current account, action and read scope.
4. A bounded [audit callback](../crates/idle-coordination/src/service/identity/audit.rs)
   receives the workspace ID, resolved contributor ID when available,
   operation family and outcome. These identifiers need access controls.
   Credentials stay with the host. Treat serialized replies and persisted
   records as private even when debug output is redacted.

## Control review

The categories follow [Microsoft's STRIDE model](https://learn.microsoft.com/en-us/azure/security/develop/threat-modeling-tool-threats#stride-model).
The highest priority is keeping account selection and workspace authority
independent. An incorrect identity or role decision affects every protected
operation that follows.

| Category | Control in the library | Check or remaining responsibility |
| --- | --- | --- |
| Spoofing | Compare the verified registration exactly before directory lookup. Check the exclusive deadline before and after lookup. Qualify subjects by protocol, issuer and realm. | Registration mismatch, account separation and expiry tests. The host must validate provider responses and refresh logout state. |
| Tampering | Resolve checkout state on the authority. Compare the original window, revision and contributor. Recheck the session and account after asynchronous resolution before synchronous dispatch. | Two-window and expiry tests check that stale work cannot update preferences. The host protects registration and directory data outside the checkout. |
| Repudiation | A started member dispatch reports one outcome on return or drop. Distinguish a typed mutation refusal from a returned receipt. | Audit tests cover refusals and interruption. The host timestamps, retains and monitors delivery. A crash can interrupt delivery. A receipt determines write state. |
| Information disclosure | Omit identity values, checkout contents and source context from the corresponding debug formatters. Exclude command data and external subjects from the audit event. | Diagnostic tests check representative private values. The host must restrict access to serialized records and prevent raw request logging. |
| Denial of service | Limit identifiers, live windows, Git reads and the checkout deadline. Keep sign-in I/O outside the writer. | Checkout budget tests cover shared time limits. The host must bound session, directory and audit callbacks, queue sizes and per-tenant load. |
| Elevation of privilege | Restrict member dispatch to checkout and invitation paths. Resolve roles locally. Require independent source policy and resource grants. No owner fallback. | Recipient, revoked membership and delayed intake tests exercise the separation. Only trusted host code may construct connections or invoke local owner entry points. |

## Before enabling a tenant

- **Identity team** — Use a maintained verifier. Confirm signature, trusted
  issuer, audience, time validity, request correlation and single-use handling
  with the configured tenant. Verify logout and key rotation. Follow the
  [federation audience requirements](https://pages.nist.gov/800-63-4/sp800-63c.html)
  and [OIDC ID token rules](https://openid.net/specs/openid-connect-core-1_0.html#IDToken).
  For SAML verify the intended service provider, destination and recipient,
  and require a persistent qualified subject. A custom adapter needs equivalent
  checks for its protocol.
- **Directory owner** — Exercise invite acceptance, removal, account changes
  and ambiguous links using separate tenants. Confirm the exact subject
  mapping and the maximum time to propagate revocations. Audience is a check
  on the connection. Configure a separate realm wherever subject namespaces
  differ. Existing qualified account keys remain stable.
- **Host operator** — Exercise audit delivery, overload, restart and retention.
  Monitor source authorization and collector outcomes separately from the
  member checkout check. Confirm that the host protects its clock, directory,
  local owner entry points and stored data. Define how to handle audit
  service outages before deployment.

[Host tests](../crates/idle-host/src/tests/workspace/federation.rs) use
deterministic verified sessions. [Interleaving tests](../crates/idle-host/src/tests/workspace/interleaving.rs)
exercise current membership and source access on live local worktrees.
These checks cover the host contract. Each actual provider integration needs
its own tenant run using the [adapter instructions](identity.md).
