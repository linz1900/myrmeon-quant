# Myrmeon 2.4.0

[简体中文](VALIDATION-2.4.0_CN.md)

A strategy can finish while an order remains open. A live acknowledgement without further fills is normal. If the order result is unknown, check open orders, fills and order history on the exchange before resubmitting. An empty lookup alone cannot prove cancellation. For Polymarket, inspect the reply field in service-status.faults.jsonl for TIMEOUT, DISCONNECTED, INVALID_RESPONSE, READ_ERROR, NO_RESPONSE_HANDLE or HTTP status and connection reuse. A network failure alone cannot identify an IP block. No global lock or automatic resend was added.

103 Polymarket tests passed on the underlying runtime change. A Windows subprocess check verified CREATE_NO_WINDOW. Full regression, visual confirmation of the window fix and live execution on the final package remain unverified.
