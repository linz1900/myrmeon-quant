# Install this Myrmeon edition alongside an earlier installation

Use a separate program directory and a fresh private ConfigRoot for this edition. Follow [Install](../INSTALL.md) to verify the ZIP and initialize the new configuration. Use a fresh dedicated PostgreSQL database for connected Paper and Live. The installer leaves existing databases, credentials, lane state and previous program files in place.

Before connecting any previously used wallet, follow the [Live account upgrade and rollback checks](live-account-upgrades.md). A fresh installation does not release the original owner's obligations.

## Keep your research workspace

Select your existing DataRoot to keep Markdown reports, research memory and user-authored Skills. Keep any raw data roots at their current paths. You can pass an existing storage settings file with `-StorageConfig` to the workspace setup and desktop launcher. This selects the file without rewriting it. Alternatively, configure the same roots in the new ConfigRoot.

Keep prior encoded catalogues, grant and approval documents, prepared lanes, strategy checkpoints, Journal records and datasets with the installation that produced them. Use this edition’s configuration examples and register compatible sources in its new research catalogue. A market capture can retain its original bytes and path even when its generated index, archive attestation or strategy state belongs to the previous format. Start new captures and connected lanes with this edition before authorizing them independently.

## Change the program entry points

Set the new program paths on your desktop shortcut, MCP host and supervisor before starting the new deployment. For MCP use the selected Python 3.12 environment and `src/myrmeon/runtime/mcp_server.py` with the new `MYRMEON_*` configuration. Keep the previous launch paths and the previous working environment available for its own records and rollback.

## Stop, roll back or uninstall

When switching an account, record its open orders and unsettled responsibility. Use the operator-approved stop and reconciliation procedure on the active deployment before another deployment can send for that account. For rollback, select the previous program and the configuration and database that belong to it. Reconcile financial responsibility before resuming sending.

The Windows helper uses `scripts/install_release.ps1 -Prefix PREFIX -Status` to inspect versioned installs. `-Rollback` verifies and selects a previous slot. `-Uninstall -Tag TAG` removes that selected program slot. Keep external ConfigRoot, DataRoot, PostgreSQL and host Skills when removing program files.

## Update an installation in the same deployment format

Verify the SHA-256 and extract the new package separately. Use its `scripts/Myrmeon.py` against the installed program from the same deployment format. Preview changes before applying. The updater validates the package, preserves local edits and defers runtime changes while affected processes are active.

```powershell
& $myrPython $newMyrmeon upgrade --program $myrProgram --package $myrZip --sha256 $myrSha
& $myrPython $newMyrmeon upgrade --program $myrProgram --package $myrZip --sha256 $myrSha --apply
```

For the optional host Parent Skill, pass its explicit path with `--parent-skill`. User-edited copies are preserved. The adopted method catalogue remains in the selected DataRoot. [RSI Workspace](../RSI-WORKSPACE.md)

## Agent entry upgrade

Install the candidate in a separate slot under the existing prefix. Keep ConfigRoot and DataRoot external. For a same-format upgrade, retain the previous slot and verify the package signature or published digest before switching. For an isolated evaluation, use a fresh prefix and synthetic data. Reconnect to the fixed launcher. Verify `get_session_context` reports the expected build, principal and adopted Parent. No changes to trading grants, research imports or database are needed.

For a Codex host already using the optional entry, rerun the installed Use-Myrmeon.ps1 with your existing root arguments and `-InstallParentSkill`. A matching stock r1–r6 bootstrap is backed up beside the file before replacement. A different host copy is preserved. Check for unconditional discovery, history or setup instructions. After explicit operator approval back up that copy and install `mcp/skills/myrmeon-parent-entry/SKILL.md` at the host's actual Skill location. Other hosts can use MCP instructions directly. Reopen the conversation to pick up changes.

The workspace catalogue and method revisions stay in place. For a deliberate method upgrade, stage the new method in a separate retained revision and adopt through the [workspace procedure](../RSI-WORKSPACE.md). Do not replace custom methods. If rolling back, repoint to the previous program and restore the saved host entry if required. Older versions ignore the new objective pointer. Confirm current work on return.
