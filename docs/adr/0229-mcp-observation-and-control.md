# ADR 0229. Separate local observations, public captures and Paper control

Accepted for the 2.5.1 candidate. Extends [ADR 0228](0228-exit-and-task-identity.md).

An Agent can help interpret an operator's records without receiving trading authority. Public captures share the desktop recording implementation. Paper calls reuse the configured Paper workflow. Private queries project selected local records. A proposal permits delivery of a draft to the operator.

* The desktop stores a separate, default-off live_read capability. Legacy grants never imply it. A private response requires current authorization even after a long read. The account binding must match. Missing evidence remains unknown. Contract lookup requires a receipt or a verified proposal association. Editing a draft cannot transfer its association. Report bounded reserve coverage and distinguish current orders from a full history.
* Capture mutation uses request identity and stop checks the selected capture within the stream operation. Paper review binds the request, operation and target to a digest. Existing approval requirements survive. A reconnect does not repeat a pending write. A verified refusal is terminal for that request. Leave an unmatched or lost outcome unresolved.
* Ordinary MCP activity records installation identity and process freshness locally. Settings rechecks the selected installation, process and permissions. A stale or absent observation cannot attest to an active connection. A copied standalone package cannot attest to an installed client.
* No new live write, credential access, connection management or self-authorization tool is exposed. Separate evidence is needed for an installed client, a controlled workspace and a registered trading account.

See the [MCP guide](../../mcp/README.md) for the call sequence.
