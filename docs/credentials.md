# Local operator credentials

For [manual contracts](manual-live.md), link the exchange account in the private
workbench's Accounts page. Strategies receive no credentials through the
[custom callback protocol](custom-strategies.md). Use the approved account
reference when selecting an execution scope. Do not distribute a key file with
a strategy or put secrets in research code, agent prompts or exported reports.

A bounded `series_authority` proposal needs explicit operator confirmation of its original scope digest. Public discovery alone grants no authority. See [interval series](interval-series.md).

Run `.\bin\myrmeon-control.exe credentials setup` as the Windows operator. The separate local console accepts the market selection, a local name and hidden credentials. It displays the signed read findings and automatically registers an identity it can independently establish for a new account. Identity discovery failure leaves the catalogue unchanged and still displays successful readings. The rotation option replaces keys for the established identity. After new registration, correction or rotation, the revision starts without Live verification or sending approval.

For an authorized private query of a saved account, run `.\bin\myrmeon-control.exe credentials read ACCOUNT` with the local name. The result includes the revision used, venue, product, configured identity, binding comparison, local sending approval for that revision, and separate read findings for TLS, private authentication and available account data. Real order authorization is reported as unevaluated. `OBSERVED` contains the projected venue values. `UNAVAILABLE` identifies an unobserved or invalid stage. A binding mismatch is reported alongside successful venue reads. The command requires the local account name and saved credentials. Run this inside the trusted operator environment and protect its output as private financial data. Use `credentials status` for redacted metadata.

- Binance Spot reads signed `GET /api/v3/account` for UID, balances, the account type and the exchange's can-trade flag when returned. Asset holdings are the free and locked balances. The local balance reader preserves the exchange's decimal strings. A `PARTIAL` balance section contains the valid rows, total input row count and errors with zero-based row indices and field names. Do not treat missing rows as zero or use a partial list as an account total. If every row fails, the section is `UNAVAILABLE`.
- Binance USD-M reads signed `GET /fapi/v3/balance` for balances and a consistent account alias. Balance and position reads preserve decimal strings and may independently report partial rows with field diagnostics. Its other signed reads report position risk, position mode and asset-margin mode independently. Live verification still requires the supported one-way and single-asset settings.
- Polymarket derives the signer from the signing key, verifies the CLOB API key against that signer, and identifies the funded account separately. The Windows setup accepts direct EOA, official legacy Proxy, official single-owner Safe, and owner-signed UUPS and Beacon Deposit wallets. If the intended wallet cannot be identified uniquely, enter its public address from Polymarket settings in the local window. The window verifies the address and shows signer, funder and detected wallet type before saving.

If the signed read discovers a different identity, the command refreshes the local record using the same credentials and returns the new revision. This clears Live verification for the newly recorded identity. Prior read-only verification alone does not block an update. An active lease, approved or used revision, recovery owner or established Live opening history preserves the existing binding and authorization. In that case the receipt still shows successful readings alongside the reason the identity was retained. Duplicate keys or identities already bound to another account in the same venue, product and environment also prevent an update.

The browser and MCP expose no venue-key entry or export. Use the [workbench access](capabilities/Workbench.md) configuration for its separate optional session passphrase.

An existing trusted local integration may call `credentials apply` with a JSON object on private stdin. Keep real secrets out of commands, URLs, environment variables, shell history, agent context and diagnostic exports. Account provisioning gives no real sending authority. Public data, Backtest and Paper work without a private venue key.

| Field or action | Required semantics |
| --- | --- |
| `action=put`, `command_id`, `account_id`, `expected_revision` | Use a fresh documented command ID. A direct retry uses the same ID and payload. Account ID is 1–64 lowercase letters, digits, hyphen or underscore. Create requires revision 0; update uses the exact current revision. Mismatches refuse. |
| `venue`, `product`, `environment` | `binance` with `SPOT` or `PERP`, or `polymarket` with `PREDICTION_CLAIM`. Credential registration accepts `LIVE_CONTROLLED` and `LIVE`. Testnet registration and verification return `TESTNET_UNSUPPORTED`. Existing Testnet entries remain visible with that status and can be removed through the usual local account controls. |
| `account_scope`, `signature_type` | Binance Spot UID or USD-M account alias with `HMAC_SHA256`. Polymarket stores the funding wallet as `account_scope` and the observed `EOA`, `POLY_PROXY`, `GNOSIS_SAFE` or `POLY_1271` signature type. The local setup resolves these fields. |
| `signer_address` | The separately verified Polymarket signer. Older direct EOA bindings use their account address as signer. |
| `credentials` | Binance `api_key` and `hmac_secret`. Polymarket `api_key`, `api_secret`, `passphrase` and controlled `wallet_seed` or production `private_key`. Controlled secret fields require the prescribed `fixture-` prefix. |
| `revoke` and `delete` | Send only action, command ID, expected revision and account ID. A used revision can still matter for read-only reconciliation. |

Windows uses user-scoped DPAPI at `%LOCALAPPDATA%\Myrmeon-credentials` with restricted user/SYSTEM ACLs and rejection of reparse paths. The credential vault stays outside the program and agent worktree. A separate Windows vault password layer is unavailable. A trusted account's own processes and Windows administrators can access that account context. Linux source support uses private 0700/0600 paths under `$XDG_DATA_HOME/Myrmeon-credentials` or `~/.local/share/Myrmeon-credentials` with filesystem protection. macOS is outside package qualification.

Before changing an in-use credential, issue and verify scoped native STOP, allow financial settlement, and exit the Service to release its lease. Writes refuse with `ACCOUNT_IN_USE_STOP_AND_EXIT` while leased. Read-only reconciliation for a previously used revision may require its retained encrypted record. Revocation cannot reclassify otherwise UNKNOWN exposure as resolved. In a native venue config `credential_ref` and positive `credential_revision` refer to the same `domain.account`. Incompatible, unavailable or reconciliation-only credentials fence sending.

## Operator-controlled Live sequence

For Binance, `credentials read ACCOUNT --config SERVICE` uses the matching Live Service file's `venue.timeout_ms` and `venue.recv_window_ms`. For `credentials verify`, include `service_config` in the private JSON request to use the same values. Standalone verification and setup use the same Service defaults of 5000 ms each. Check and synchronize the system clock when Binance reports `-1021 INVALID_TIMESTAMP`.

For a first Polymarket connection see [one reviewed operator action](lane-operations.md#first-polymarket-connection). The existing manual procedure remains available.

1. Inspect the redacted account after approved `credentials setup`. Onboarding leaves `live_enabled` false.
2. If the operator has authorized private read verification, pass `{"account_id":"ACCOUNT","expected_revision":1}` privately to `credentials verify`. It signs only the supported account read. Success is `LIVE_ACCOUNT_READ_VERIFIED`. Binance USD-M checks the declared account and supported account settings.
3. Pass the specific private lane `{"service_config":"ABSOLUTE_FILE"}` to `credentials inspect-live`. Match the official route, lane digest, risk, manual operator, funding source, exact strategy grants and required components to the original account. `inspect-live-worker FILE` validates the chosen Worker program identity. See [Operating scope](capabilities/Modes-and-operations.md).
4. If authorized, `credentials authorize-live` requires the account ID, expected revision and reviewed Service config path. It binds a digest of the exact configuration. Omit `capital_management` on new reviews. Preserve the [approved original and ledger](live-account-upgrades.md) when resuming an existing owner. Starting an approved lane or installing a strategy remains subject to economic recovery, scope, strategy validation, risk and STOP.

For an existing dedicated pool with approved unallocated funds, the existing approval binds the exact credential revision and Service baseline. The operator uses `Myrmeon.py capital grant` and `capital revoke` for the independent capital authorization. The private credential store records exact operator reviews. The account owner's Journal determines whether an economic command was durably applied. [Existing pool permissions](lane-operations.md#set-up-a-capital-managed-live-owner)

The distribution verification uses an isolated synthetic controlled credential and checks that private material does not appear in receipts or stored file bytes. It makes no external private requests. [Release notes](../RELEASE-NOTES.md) · [Capabilities](../CAPABILITIES.md)

For native Binance and Polymarket exchange connections, set `MYRMEON_EXCHANGE_PROXY` in the actual Reader, Service and credential verifier launch environment. Use `direct` or the user-provided `http://host:port` of an HTTP CONNECT proxy. Ask for their address; do not guess a port. Use the same setting when launching each process, including on restart. On Windows, a user environment variable persists for newly launched applications. Existing processes retain their own environment. Private HTTPS stays authenticated to the original venue. No proxy password, SOCKS, PAC or automatic Windows proxy discovery is supported by this setting. A successful public probe is separate from a private account verification.


## Polymarket balances, positions and rotation

`credentials read ACCOUNT` reports signed CLOB collateral, Polygon pUSD held by the funding wallet, and current open positions from the public Data API v2 as separate observations. Collateral uses six decimal base units. Positions use the public wallet address and may remain readable when the CLOB key is unavailable. The private collateral row stays available when the public positions endpoint fails. The receipt distinguishes an empty observed page from an unavailable or incomplete read. For a smart wallet, a divergent CLOB amount is reported separately from the address-specific chain balance.

Choose **使用已保存的凭据并核验** to reuse the saved binding or **轮换凭据** to change API material for the same signer and funding wallet. An unencumbered legacy record can be corrected after the local wallet review. A prior approval, recoverable use or active account lease blocks transferring the binding. New and rotated versions require separate sending authorization before a Live lane can use them. The Windows setup supports owner keys. Session keys, arbitrary ERC-1271 contracts and multi-owner or multi-threshold Safes require a different integration.

The setup uses HTTPS Polygon reads. `MYRMEON_POLYGON_READ_RPC` selects an approved read-only RPC. The default comes from the official SDK production environment. The Live lane separately records the exact `service.venue.polygon_rpc_url` in its reviewed configuration. The product uses only read operations on Polygon for account authority, balances and reconciliation. [Polymarket wallet guide](../mcp/POLYMARKET.md)

The [personal desktop](manual-live.md) uses the current user's account vault and keeps personal control files under ConfigRoot/personal. Agent proposals contain data only. Do not include credentials in a draft. A separate sealed operator profile is optional for OS isolation. Existing accounts are not migrated automatically.
