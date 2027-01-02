# ADR-0233 · MCP tool audience

## Scoped stop clarification

The default audience for `request_stop` stays Parent because omitting the strategy stops the entire Paper lane. The additional `myrmeon/strategyAudience=research` hint applies only when a client requires a nonempty strategy and verifies ownership at dispatch. An unmodified client must continue to honor the default audience. This hint carries no service authority and never grants access to the Live lane. The native schema remains compatible with existing operator clients. The companion makes strategy mandatory even for Parent.

Adopted in development on 2027-01-02. Extends [ADR-0229](0229-mcp-observation-and-control.md).

Quant capability checks apply to a principal. An Agent can share that principal among several roles. A read-only hint alone also covers private accounts. Inferring a role from prose or duplicating the catalog in every client would drift as tools change.

The [policy module](../../mcp/myrmeon_mcp_policy.py) derives the intended audience from existing groups, with exceptions for global controls, live reads, proposals, navigation, objective management and human storage administration. Unclassified names default to human. The [server](../../mcp/myrmeon_mcp_server.py) publishes the value under `_meta["myrmeon/audience"]`. An ordinary local read can inherit both its audience and standard effect hints through one group membership. A research audience alone says nothing about side effects.

Clients can narrow access or keep a dedicated command path. Other clients can ignore the extra metadata. Server authorization, receipt validation and human approvals remain independent of client interpretation. Reconsider this design if Quant gains authenticated per-role principals. See [source validation](../../TESTING.md#tool-audience-validation).
