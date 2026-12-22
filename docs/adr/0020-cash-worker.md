# ADR 0020 · Cash contracts and external workers

[简体中文](0020-cash-worker_CN.md)

The private desktop stages a selected Python or Rust executable by source digest when the user confirms a continuous contract. Each managed worker receives its own profile. The native worker retains execution, accounting and recovery responsibilities. Composition and proposal delivery only convey data.

A registered Polymarket outcome may differ from the opening market. The service looks up the exact claim by instrument. The grant, strategy book and contract must agree on that instrument during activation and recovery. A worker can reuse its subscription. No additional market is included in a grant by default.

For immediately dispatched strategy orders, publish the updated local reservation view to the gateway before handing over the order. The normal event flush still handles Journal delivery. This closes a race where the gateway could see an approved order before its reservation. There is no database wait or change to the account checks. A recovered receipt alone does not restart a live strategy.

See [worker setup](../custom-worker-template.md) and [validation](../../VALIDATION-2.3.1.md).
