# M2 Sandbox Boundary: Identity Contract

**Status:** proposal only. This note defines one small M2 design decision: how the gateway should learn which tenant is making a request. It does not implement a sandbox, IPC transport, OCI integration, or authentication mechanism.

## Required invariant

A workload must not be able to select its own `TenantId`, policy, or quota. The trusted host-side supervisor establishes the tenant identity and binds it to the workload's gateway session. The gateway uses that binding for every request in the session; identity and policy are not accepted from request payload fields.

```text
trusted supervisor
  ├── creates tenant policy and quota
  ├── starts/owns the sandbox
  └── binds sandbox session to TenantId
             |
             v
       COG gateway
       ├── resolves session → tenant
       ├── checks policy and quotas
       └── dispatches approved GPU operations
             |
             v
       backend / GPU driver
```

## Boundary requirements

- Tenant workloads receive neither a `Tenant` object nor authority to construct one for gateway decisions.
- The gateway resolves a trusted session identity to host-configured tenant policy and quota before handling requests.
- A request payload cannot change its session's tenant, policy, or quota.
- Unknown, expired, or revoked sessions fail closed.
- The sandbox does not receive direct access to GPU device nodes or the host driver; GPU work goes through the gateway.
- Session teardown must stop accepting requests and trigger the existing allocation cleanup path. Real-device cleanup and scrubbing guarantees remain backend-specific and must be tested separately.

## Transport is not decided here

M2 still needs to choose and review an IPC/runtime integration (for example, an OCI runtime or containerd shim). The transport must provide a trustworthy way for the supervisor to bind a connection to the sandbox it launched. A tenant-supplied ID in a message is not sufficient authentication. No particular socket mechanism, credential API, or sandbox implementation is assumed by this document.

## Small M2 acceptance checks

Before treating an integration as a security boundary, tests should demonstrate that:

1. A sandbox cannot impersonate another registered tenant by changing request data.
2. Unknown and revoked sessions are denied before reaching the backend.
3. Policy and quota values come from trusted host configuration, not workload input.
4. The sandbox cannot open the host GPU device directly under the configured runtime boundary.
5. Teardown rejects new work and runs the documented allocation cleanup path.

Passing these checks would validate only the tested host/runtime configuration. It would not establish hardware memory isolation, secure erasure from all GPU caches, resistance to side channels, or preemption of non-preemptible kernels. Those limits remain part of the threat model.
