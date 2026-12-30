---
name: myrmeon-context-management
description: Retrieve research evidence, prepare usable task context, preserve conditional findings and repair research navigation in Myrmeon. Use when a material question lacks context, a task needs a handoff or context reduction, an analysis needs its memory entry, or stale references obstruct work.
---

Load for a continuity, evidence or context task. Start with an explicit objective or supplied reference. Never scan memory on activation or resume from recency alone.

Any research agent may apply this method directly. Use `AGENTS.md` for installation locations and the reporting contract, and `RSI-CHARTER.md` for evidence and retention principles. The research task retains responsibility for its direction and conclusions. Apply the operations needed for the current work, directly or through a relevant delegated task.

## 1. Identify the needed context operation

**1.1** Start from the current question, supplied material and known artifact references. Determine whether the useful output is located evidence, a concise task context, a memory entry or a repaired reference. Access a known relevant artifact directly. Reuse sufficient supplied content; a lookup need not produce a new persistent note.

**1.2** Establish what the missing information must resolve. Distinguish a historical result, an interpretation, a current product-state observation and an instruction supplied for the active task. For current task or lane status, use the corresponding product record through the entry points in `AGENTS.md`; a memory note describes an earlier observation.

## 2. Locate and trace relevant evidence

**2.1** Use exact task, strategy-version, dataset or report identities when available. Otherwise search relevant existing navigation, filenames, metadata and text using the question, mechanism and material conditions. Try alternative terminology when a name is too narrow. A similar strategy name is a lead; compare the actual study before treating it as the same work.

**2.2** Inspect promising records beyond their title or search excerpt. Identify the claim, its source, the version or observation period, and the conditions under which it was obtained. Follow report-to-task or data references when needed to establish a material premise. Inspect linked or indexed corrections when relying on an important older finding. Repeated summaries of the same result remain one evidence source.

**2.3** Use discovery failures to refine the search. A stale entry may call for a search by stable identity or an earlier name; a missing premise may require the underlying report; a contradiction may require both studies and their assumptions. Expand when the issue appears to affect other relied-upon results. Return located evidence, material differences and unresolved gaps without treating an incomplete index or limited display as an exhaustive history.

## 3. Prepare and reduce working context

When an operating decision matters for future work, retain its basis, the action actually taken, its observed result and the conditions that would prompt reconsideration in the existing task context.

**3.1** Select the material needed to answer the question or continue the task. Keep relevant findings, assumptions, competing explanations, unresolved gaps and evidence references. Preserve qualifiers that change the meaning of a claim. When several summaries derive from the same source, consolidate their repetition while retaining any distinct interpretation or disagreement.

**3.2** Keep different conditions visible during compression. For example, an unfavorable result under one liquidity and cost assumption and a promising result under another do not support a single unconditional verdict. Describe the difference and any missing comparison. Keep retrospective explanations distinguishable from information available at the strategy's decision time; market descriptions and their granularity may evolve.

**3.3** Preserve recoverable references for the claims that matter: a report and section, task or run identity, strategy version, method revision actually used, dataset identity, or available digest as appropriate. For mutable sources, retain the revision or relevant excerpt needed to recover the meaning. Use known access conditions to decide whether references suffice or necessary excerpts must accompany them. Mark inaccessible or missing material. Keep supplied task instructions and proposed next steps distinct from quoted research evidence.

**3.4** When revising a working summary, compare it with the relevant source material and current task state where necessary. Remove duplicated narrative and obsolete pending actions while retaining material counter-evidence and unresolved questions. Preserve the source relationships of older conclusions that still matter. Avoid repeatedly compressing summaries without recovering the source qualification when a consequential claim depends on it.

## 4. Preserve findings and corrections

**4.1** After the relevant analysis exists, write the short memory entry required by `AGENTS.md`, linking the authored report and its evidence. Extract the reusable finding and its material conditions; retain important limitations. During unfinished research, record an emerging hypothesis or interim result as such in the working context. That record does not imply the objective or report is complete.

**4.2** Use a compact structure suited to the finding. The following information can be expressed as a short paragraph, bullets or a table; omit elements that do not apply rather than inventing values.

| Information | What to retain |
| --- | --- |
| Finding and status | What was observed or concluded, and whether it is an observation, interpretation or hypothesis. |
| Conditions | The data, timing, market characteristics, strategy version or execution assumptions material to reuse. |
| Basis | The report and relevant evidence references. Identify the source actually consulted; reading an analysis report does not mean its raw results were independently checked. |
| Limits | Missing evidence, counter-evidence, unresolved alternatives and what remains untested. |
| Relation to earlier work | A correction, an additional condition, a conflicting result or another useful connection, when applicable. |

**4.3** Distinguish correcting an error from adding evidence under different conditions. Link a correction to the affected earlier claim and explain what changes. Preserve both conditional findings when neither supersedes the other. If the relationship remains unresolved, keep that disagreement visible. Retain original reports and evidence; revise derived interpretations through the linked history.

**4.4** Use separate records for concurrent findings. For a shared summary or index, use an available version-aware update or coordinate a writer and reconcile the proposed change against current content. If a conflict cannot yet be resolved, preserve the contribution separately with its references. Do not silently replace another agent's newer work.

## 5. Store context and maintain navigation

**5.1** Use the workspace locations in `RSI-WORKSPACE.md`. Keep authored reports under `research-reports/` with the existing report metadata. Store working context, short findings and navigation outside that report directory. Reuse an adequate existing task note or memory arrangement; create additional context files when they help the current work.

**5.2** When navigation needs updating, establish the durable record first, then revise the affected pointers. Identify the record's subject and keep detailed analysis in that record. Reuse adequate existing discovery routes, including filename or text search. Prefer a small change to an affected entry over rebuilding a catalog; add an index only when it improves retrieval.

**5.3** Repair misleading or broken references needed for the current task or an assigned maintenance operation. Handle other defects when their effect on retrieval warrants the work. Preserve unique information before shrinking an old general note. When reorganizing, retain useful aliases, redirects or cross-references so earlier terminology still leads to the evidence. Add or change classifications when actual research reveals useful distinctions; leave unresolved structure explicit.

**5.4** Rebuild a broader index when a demonstrated coverage or retrieval problem warrants it. Otherwise work from changed artifacts and affected references. State remaining discovery limitations. Keep actual user context, indexes, reports and evolved research in the external data root; distribute only intended product methods, templates and initialization material with a release.

## Relationship to the workspace document

`RSI-WORKSPACE.md` describes the initial physical arrangement, revision references and required loading integration. This method describes how agents retrieve, prepare and maintain the information in that workspace. It consolidates the earlier Research Context draft into one Context Management method; there is no separate result-recording guide to maintain.

## Prediction studies

When retaining prediction studies, store run ID, source commitment, experiment ID, evidence type, exclusion set and prospective or retrospective status. Keep failed cases and distinguish proxy observations from native executions.

## Selective recovery

Use DataRoot/WORKSPACE-MAP.md to locate resources as needed. For the objective at hand recover relevant context and evidence. Consult prior traces, tools or historical findings selectively. Treat past observations as conditional. Parent maintains working context and the independent Reviewer maintains its own trace and notes. Avoid duplicate summaries and startup inventories.
