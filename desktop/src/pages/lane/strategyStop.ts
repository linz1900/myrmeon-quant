import type { OperatorReceipt, OperatorStatus, StrategyStopReceipt } from "../../api";

export type StopEvidence = { receipt: StrategyStopReceipt; latestNs: bigint };

const text = (value: unknown) => typeof value === "string" && value.trim().length > 0;
const timestamp = (value: unknown) =>
  typeof value === "string" && /^[1-9]\d{0,18}$/.test(value) ? BigInt(value) : 0n;

export function matchesSubmission(row: OperatorStatus, id: string, original?: OperatorReceipt) {
  return row?.id === id && text(row.revision) && !("durable_ack" in row) &&
    (!original || (original.strategy === row.strategy && (!original.account || original.account === row.account)
      && (!original.contract_id || original.contract_id === row.contract)));
}

function sameScope(row: OperatorStatus, receipt: StrategyStopReceipt) {
  return row?.id === receipt.id && row.account === receipt.account && row.strategy === receipt.strategy
    && row.contract === receipt.contract && row.continuous === true &&
    (receipt.target === "CAPITAL_CONTRACT"
      ? row.additional_book === true && Number.isSafeInteger(receipt.generation) &&
        receipt.generation > 0 && row.capital_stop_generation === receipt.generation
      : receipt.target === "STRATEGY_TAG" && row.additional_book === false && receipt.generation === null);
}

export function stopEvidence(review: OperatorStatus, receipt: StrategyStopReceipt): StopEvidence | undefined {
  if (receipt?.schema !== "myrmeon-strategy-stop-receipt/1" || receipt.durable_ack !== true ||
      typeof receipt.replayed !== "boolean" || !text(receipt.command_id) || !text(receipt.contract) ||
      !text(receipt.account) || !text(receipt.strategy) || !text(receipt.revision) ||
      receipt.revision !== review.revision || !sameScope(review, receipt)) return;
  const received = timestamp(receipt.received_at_ns);
  const observed = timestamp(review.observed_at_ns);
  if (!received || !observed) return;
  return { receipt, latestNs: received > observed ? received : observed };
}

// The reviewed revision belongs to the receipt. A later risk update may change
// the snapshot's opaque revision. Order observations by time, never by digest.
export function afterStop(evidence: StopEvidence, row: OperatorStatus): StopEvidence | undefined {
  const observed = timestamp(row?.observed_at_ns);
  if (!sameScope(row, evidence.receipt) || !text(row.revision) || typeof row.stopped !== "boolean" ||
      typeof row.restored !== "boolean" || observed <= evidence.latestNs || "durable_ack" in row) return;
  return { receipt: evidence.receipt, latestNs: observed };
}
