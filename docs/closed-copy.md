# Offline comparison of a stopped controlled copy

## Program changes on stopped controlled copies

Keep the two archive inventories in separate private directories. For the same manifest use the existing interruption capture. When the executable changes, supply `previous_manifest` from the original copy and `successor_objects` as the complete digest-to-bytes inventory of the independently captured later copy to `capture_interruption`. Retain the returned observation digest separately. This writes `myrmeon-interrupted-archive/2`. The [example driver](../../plans/2.5.0/harness/qa_forward_closed.py) uses a replacement executable for a compatibility rehearsal.

Pass the exact original copy on standard input to `myrmeon-control repair-closed-archive ORIGINAL_PIN ORIGINAL_OBJECTS OBSERVATION_PIN LATER`. Supply absolute private directories. Verify the returned bytes through `verify-closed-archive` with their new digest and the later inventory. A failed check leaves both originals in place. Preserve the refusal. Never point a Service at the diagnostic or activate an earlier writer. The [compatibility rule](adr/0200-program-boundary.md) requires the identical historical terms and a strictly longer Journal.

## After an interrupted rehearsal · 29 December 2026

Use only the private controlled copy below. Preserve the original pin independently. These commands read the original raw copy from standard input and accept absolute local directories. Use binary streams without newline translation.

1. Run `myrmeon-control export-closed-comparison ORIGINAL_PIN OBJECTS` and retain the exact standard output after successful exit. The canonical read-only diagnostic has no trailing newline. Confirm its SHA-256 against `verification.comparison` from `verify-closed-archive`. Preserve the diagnostic with the same privacy controls as the economic image.
2. Collect the current stopped copy and five outside histories again under independent writer exclusion. Read back the actual stored diagnostic. In [closed_archive.py](../tools/closed_archive.py), call `capture_interruption(later, original_pin=pin, current=current_bytes, histories=histories, comparison=observed_bytes)`. Supply an absent absolute directory and byte values for `worker`, `commands`, `authority`, `external_delivery` and `published_checkpoints`. Retain the returned observation pin independently. Never substitute a regenerated comparison or old history for a missing observation.
3. Run `myrmeon-control recheck-closed-archive ORIGINAL_PIN OBJECTS OBSERVATION_PIN LATER`. The only success is `READ_ONLY_COMPARISON` with `send_authority` false. Exit 2 with `FORWARD_REPAIR_REQUIRED` means retain both observations and investigate with a capable reader. Never restore an earlier writer from this result.

The current copy and exported comparison each have a 64 MiB limit. Ordinary manifest JSON remains capped at 16 MiB. These checks establish agreement of supplied evidence. They cannot authenticate its collection or detect omitted activity shared by both sources.

Private development only. A newly built `myrmeon-control` can compare the original bytes of an independently captured LIVE_CONTROLLED copy. No endpoint, service configuration or trading credentials are used. The [decision](adr/0167-closed-copy.md) explains the supported producer boundary. Older supervisor reports without `shutdown_boundary` cannot establish this comparison. Preserve those reports unchanged.

## Inputs

Use a private copy made before the next launch replaces the supervisor status. The reader takes exactly one SHA-256 argument and reads at most 64 MiB of UTF-8 JSON from standard input. The digest must come from the original capture held separately. Newlines and byte order matter. Exclude credentials, tokens, private keys and personal data. Use only isolated synthetic inputs.

| Field in the captured object | Source |
|---|---|
| `schema` | `myrmeon-closed-copy/1` |
| `opening` | Original canonical Core state at sequence zero with the original configuration |
| `events` | Complete ordered domain events from sequence one through the shutdown marker, after independent verification of the Journal envelopes |
| `checkpoint` | Original Core state or supported economic recovery image at a prefix on that stream |
| `end_state` | Original reader's semantic digest at the last event |
| `stop` | Original durable STOP record for this writer |
| `supervisor` | Final EXITED lane status containing the committed seal, distinct from the Service status |
| `frontiers` | Nonzero 64-digit hexadecimal digests for `run_manifest`, `worker`, `commands`, `authority`, `external_delivery` and `published_checkpoints` from the original independent observations |

`run_manifest` refers to the historical build, rules, calendars, data and strategy bindings. The verifier binds this digest to the result. It does not retrieve or interpret those external documents.

## Historical inventory

For a new synthetic controlled capture only, [closed_archive.capture](../tools/closed_archive.py) accepts a fresh absolute output directory with an existing parent. Supply the original opening, events, checkpoint, end state, STOP and supervisor observations. For the other keyword arguments use the following inputs.

| Argument | Input |
|---|---|
| `binaries` | Original byte strings under `service`, `journal` and `worker` |
| `models`, `features` | Original model definitions as bytes and a sorted list of distinct enabled feature names |
| `strategies` | List of native manifest validation requests with program, component plan, manifest and execution scope. One version per strategy. |
| `rules`, `schedules` | Map each original rule version to its retained definition bytes. Supply a list of original schedule byte strings matching the schedule digests. |
| `cuts` | Native market cut objects for this instrument, including each exact cut reference |
| `observations` | Original captured byte strings for `worker`, `commands`, `authority`, `external_delivery` and `published_checkpoints` |

The writer creates `objects` first and `copy.json` last. It returns the SHA-256 of that file. Preserve this value independently before using the copy. An incomplete directory is not a published copy. Do not overwrite it or issue a replacement pin for disputed history. No program path, service endpoint or credential belongs in the archival payload. Keep the private directory immutable and exclude concurrent changes during reading.

For this form use `myrmeon-control verify-closed-archive <originalPin> <absoluteObjectsDirectory>` with the exact original `copy.json` bytes on standard input. Only use a trusted current control executable. On Windows specify an absolute local drive path. The reader rejects links, reparse points, missing or empty objects and inconsistent inputs. It permits 8 GiB of archive reads per invocation and 16 MiB per parsed dependency document. Opaque files are hashed incrementally. The existing copy input limits still apply.

Success returns `myrmeon-closed-archive-result/1` with the original comparison, counts and `send_authority=false`. Exit 2 without output means verification failed. Do not infer operator approval, Worker equivalence, ownership or permission to restart. The collector verifies that the supplied artifacts match the pinned inventory. It cannot certify that an external party captured the correct files or that a program was actually run. See [ADR 0169](adr/0169-controlled-archive.md).

## A missing checkpoint on a canonical copy

`myrmeon-control rebuild-closed-copy <originalPin>` reads a private JSON object from standard input, capped at 64 MiB. Use the independently retained SHA-256 of the complete canonical copy from **before** the checkpoint was lost. The canonical bytes use UTF-8, ordered keys, minimal escaping and no spaces outside strings. A single original line terminator is supported when declared. Other serializations remain eligible only for the original verification procedure with intact bytes.

Supply four required fields. Only when the original capture ended with a line terminator, also set `line_ending` to `LF` or `CRLF` exactly as recorded. The reader never tries alternate encodings.

| Field | Required value |
|---|---|
| `schema` | `myrmeon-closed-copy-rebuild/1` |
| `copy` | The original stopped copy with an explicitly absent `checkpoint` represented by JSON null. All other fields must survive intact. |
| `checkpoint_sequence` | Original integer split from zero to the terminal event sequence inclusive |
| `checkpoint_schema` | Original `myrmeon-core-state/2`, `myrmeon-economic-recovery-image/3` or `myrmeon-economic-recovery-image/4` |

Use this only for confirmed absence. Keep any damaged or conflicting originals for investigation. Never clear an existing checkpoint to resolve disagreement. The reader reconstructs the historical bytes, checks the original digest and runs both replay routes. A refusal exits 2 without a result. If any required fact is unavailable, preserve the original history and hold the affected writer stopped.

Keep successful output private. `myrmeon-closed-copy-rebuilt/1` includes the original verification and a `forward_comparison` with the checkpoint digest and the compact image at the sealed **end**. It may include sensitive state. Do not log its contents, extract a writable checkpoint or point a Service at it. This command cannot reconcile a later external action. See [ADR 0168](adr/0168-offline-rebuild.md).

## Reading an existing private copy

In PowerShell set `$control` to the rebuilt executable path, `$copy` to the original private JSON copy and `$originalPin` to its independently retained SHA-256. Pass the bytes unchanged. From the private checkout use the test interpreter.

```powershell
& ..\testpy\Scripts\python.exe -X utf8 -B -c "import subprocess,sys; f=open(sys.argv[2],'rb'); sys.exit(subprocess.run([sys.argv[1],'verify-closed-copy',sys.argv[3]],stdin=f).returncode)" $control $copy $originalPin
if ($LASTEXITCODE) { throw 'Retain originals for forward review' }
```

A successful `myrmeon-closed-copy-result/1` contains the source and comparison digests, historical manifest digest, sequence, event ID, obligation count and `send_authority=false`. An outstanding obligation still requires reconciliation. A mismatch returns exit code 2. Preserve both copies and compare the independently observed frontiers. Do not lower a cursor, substitute a new digest or select an earlier writer based on this result.
