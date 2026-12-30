---
name: myrmeon-strategy-operations
description: Form and revise operating judgments from actual market and execution evidence; connect research to decisions about starting, continuing, changing or ending trading activity, and evaluate the consequences. Use for operating existing strategies or considering new trading activity.
---

Load for an operating decision or requested lane inspection. Activation alone never requests deployment, a private read, recovery or an order. Recheck trusted live state and exact grants for each operation.

# Strategy operations

Use `AGENTS.md` for working arrangements and product entry points, `RSI-CHARTER.md` for governing principles, Parent for research organization and evidence evaluation, and Context Management for retrieval and continuity. This method connects evidence to operating decisions. Any agent undertaking that work may use it; a separate operator role is not required. The following are useful lines of inquiry, not a mandatory sequence.

## 1. Establish the operating judgment

Identify the decision that matters now: whether to initiate or continue a trade or strategy, alter its behavior, investigate an alternative, or stop. For an existing deployment, establish the actual version, observed activity, exposure and relevant outstanding commitments. Recover the rationale and conditions under which the strategy was expected to work. For a new objective, identify the market opportunity or unanswered question that would justify trading; an open research assignment need not begin with a candidate strategy.

Make the basis of the current judgment explicit enough to be revised. What is expected to happen, under what conditions, and what observation would materially change the next action? Continuing a strategy can be a positive decision when its rationale still holds, or a limited decision to collect informative evidence. Distinguish those cases. An absence of evidence, including too few realized opportunities, is not evidence that the strategy works or fails.

Choose observation sources and review timing according to how the judgment could become outdated. A short-lived execution discrepancy, a change in an event's information set, and a slowly changing market relationship may warrant different observations. Consider both scheduled reviews and material changes in conditions; revise the cadence when it no longer serves a decision. Do not treat monitoring as a substitute for the native strategy's risk controls.

## 2. Turn feedback into discriminating research questions

Compare what the strategy expected with what actually happened, at comparable conditions and decision-time information. Investigate discrepancies or favorable new observations that could change an operating decision. Specify competing explanations and an observation or comparison that would help distinguish them. Ask what action would differ if each explanation were true. Use existing research methods and auxiliary analysis to obtain that evidence; the investigation need not interrupt unrelated running strategies.

For example, when returns fall below expectations, examine the opportunity, the decision and the execution separately. These are possible comparisons, not required metrics:

| Suspected difference | Useful evidence and comparison | Implication for the operating judgment |
| --- | --- | --- |
| The original opportunity is less frequent or no longer has the expected predictive value | Compare signal-conditioned subsequent outcomes and opportunity frequency under comparable market conditions, using the information available at each signal. | Reconsider the strategy premise, applicable market conditions or alternative signals, rather than automatically tuning execution. |
| The opportunity remains but orders do not capture it | Compare decisions and eligible opportunities with submitted orders, rejections, fills, arrival prices, available depth, fees and slippage. Separate missed orders from unfavorable subsequent prices. | Investigate execution assumptions or operational constraints before treating the signal as invalid. |
| Observed behavior differs from the intended strategy | Compare the actual deployed version, input visibility, data completeness and outputs with relevant reference evidence or a reproducible replay. | Correct a data or product problem through the appropriate route; do not tune a strategy to compensate for a defect. |
| Exposure or market behavior changed while the strategy appeared profitable | Examine the source of returns, exposure, concentration and changes in costs or liquidity. Compare explanations that do and do not rely on the strategy's intended mechanism. | Reconsider sizing or continued operation even if recent returns look favorable. |

A profitable period may reflect favorable market exposure rather than the intended signal. A losing period may arise from expected variability rather than a broken premise. Use suitable baselines, matched conditions, and uncertainty when they can distinguish these explanations. Extract data through Myrmeon and use suitable analytical tools; not every question needs a backtest. Separate a change in the underlying strategy premise, a change in execution assumptions, and a correction to the interpretation of earlier results.

Research may uncover a better opportunity unrelated to the current deployment. Develop or compare alternative candidates alongside existing activity when useful. Conversely, when there is no active strategy, a promising observation is a reason to investigate a decision, not an obligation to create or trade a strategy. Make the question, decision it informs and remaining uncertainty available to the research work; use Parent's methods where coordination or broader inquiry helps.

## 3. Choose an operating response

Use the findings to choose what to do now. Match the scale and reversibility of the response to the evidence and consequences. A confirmed implementation fault may justify a focused correction; an apparent change in signal value may justify a conditional revision or a new candidate; inconclusive evidence may favor continued observation or no trading. Compare alternatives rather than treating a parameter change as the automatic response to every discrepancy.

Identify what the proposed response is expected to change and what evidence would support or contradict it. Before acting on a concrete trade decision, check whether the opportunity and its assumptions still hold. For ongoing strategy changes, distinguish the candidate being researched from the version actually running. Check the installed capabilities and operating instructions for the intended action. Inspect the execution result before judging the action's effect.

Do not postpone a warranted protective response merely to complete an analysis. Where immediate action is not necessary, compare the cost of acting now with the information that could be gained by observing or investigating further. A legitimate outcome of an operating or exploratory task is to continue without a change, to defer a decision, or to make no trade.

Ordinary MCP has no capital tools. The [legacy grant workflow](../../../docs/lane-operations.md#set-up-a-capital-managed-live-owner) requires an existing approved `UNALLOCATED` pool for Live. Only the local operator can grant, delegate or revoke. Internal MCP activation and managed single submission are simulation only. For personal Live proposals, leave confirmation and execution to the desktop operator.

For managed Candle, compose an ordered CPU `online.candle` version 2 continuous contract and confirm its exact pinned artifact and verified model adoption. Check the independent continuation evidence when recovering a historical model. [Managed contract deployment](../../../docs/lane-operations.md#set-up-a-capital-managed-live-owner)

## 4. Learn from the actual consequence

After a consequential action, inspect what the product and market actually did. Establish whether the intended change took effect, whether the earlier discrepancy was reduced, and whether any new one emerged. An accepted request, a changed deployment, execution behavior and an improved research result answer different questions.

Use a comparison that addresses the original reason for the action. For instance, if a change was intended to reduce missed opportunities, inspect opportunity-to-order and order-to-fill behavior under relevant conditions before crediting changes in total return to that adjustment. If a new signal was adopted, test its premise rather than judging it only by the next profitable or losing trade. If the available follow-up is too short or conditions changed, retain the uncertainty and choose the next informative observation.

Revise the operating judgment in light of this evidence. Identify which assumption or explanation changed, what remains unresolved, and when it is worth reconsidering the decision. Feed meaningful findings into the existing research and context methods, including evidence that argues against an adopted strategy or suggests a new line of inquiry. Preserve enough of the decision, conditions, action and actual result to resume without inventing a separate record for every observation. Use the same method in interactive or unattended work; the working arrangement determines communication, not the quality of the operating reasoning.

## Prediction studies

Prediction study estimates cannot authorize trading. Before treating an apparent advantage as executable, check visibility at arrival, depth, costs, settlement and native evidence. Retain negative transfer results.
