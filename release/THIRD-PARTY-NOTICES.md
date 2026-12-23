# Myrmeon third-party notices

This file is part of the Myrmeon Quant distribution. It accompanies the third-party
licence bundle in `third-party/` and the machine-readable inventory
`third-party/LICENSES-INDEX.json`. Keep this file and that directory together when you
copy or redistribute this package.

## 1. Myrmeon project licence

Myrmeon Quant source code and the project-owned content in this package (documentation,
configuration templates, synthetic datasets, scripts, brand artwork) are licensed under the
PolyForm Noncommercial License 1.0.0; see the top-level `LICENSE` file. Nothing in this notice changes the licence of
Myrmeon itself.

## 2. What this package redistributes

The following third-party components are included in, or compiled into, the files of this
package. Their licence texts and copyright notices are reproduced in `third-party/`.

| Where | Third-party components | Licence summary | Licence texts |
| --- | --- | --- | --- |
| `bin/*.exe`, `bin/examples/*.exe` (8 + 2 native Rust executables) | 293 Rust crates statically linked from `native/Cargo.lock` | mostly MIT / Apache-2.0 (mostly dual-licensed `MIT OR Apache-2.0`); 2 MPL-2.0 (`fastrlp` 0.3.1/0.4.0); 2 CDLA-Permissive-2.0 (`webpki-roots` ×2) | `third-party/rust-native/<crate>-<version>/` |
| `desktop/Myrmeon.exe` (Tauri + React workbench) | 212 Rust crates (Tauri 2.13.0, wry, tao, the Tauri plugins, Windows bindings, …) plus 6 bundled JavaScript packages | MIT / Apache-2.0 (dual); 4 MPL-2.0 (`cssparser`, `dtoa-short`, `option-ext`, `selectors`) | `third-party/rust-tauri/<crate>-<version>/` and `third-party/javascript/<package>@<version>/` |
| `desktop/Myrmeon.exe` (embedded Microsoft loader) | Microsoft WebView2Loader (statically linked; copyright Microsoft Corporation, 3-Clause BSD) | BSD-3-Clause | `third-party/microsoft-webview2/` |

Bundled JavaScript packages (compiled into `desktop/Myrmeon.exe`): React 19.3.1,
react-dom 19.3.1, scheduler 0.28.0, `@tanstack/react-query` 5.108.5,
`@tanstack/query-core` 5.108.5 (MIT) and `@tauri-apps/api` 2.13.0 (Apache-2.0 OR MIT).

The complete list — with exact versions, SPDX expressions, per-file SHA-256 hashes and the
obligation recorded for each component — is in `third-party/LICENSES-INDEX.json`. Missing
licence files are covered by the canonical SPDX texts in `third-party/canonical/`.

## 3. Special retention and notice obligations

* **Apache-2.0 NOTICE retention (§4(d)).** `parquet` 60.2.0 (linked into
  `myrmeon-replay.exe`) is Apache-2.0 and ships an upstream `NOTICE.txt`; it is reproduced
  verbatim at `third-party/rust-native/parquet-60.2.0/NOTICE.txt` and must not be removed.
  It credits the Apache Software Foundation, the `chronoutil` crate (MIT) and the
  `compact-thrift` project (Apache-2.0).
* **MPL-2.0.** `fastrlp` 0.3.1/0.4.0 (native), and `cssparser` 0.38.0, `dtoa-short` 0.3.5,
  `option-ext` 0.2.0, `selectors` 0.41.0 (desktop) are under MPL-2.0. The MPL-2.0 text is in
  `third-party/canonical/MPL-2.0.txt` (and in each crate directory where upstream ships it).
  These crates are used **unmodified**; their source is available from crates.io at the
  exact version recorded in `third-party/LICENSES-INDEX.json` (and from the crate checksums
  recorded in `native/Cargo.lock` / `desktop/src-tauri/Cargo.lock`). No MPL-2.0 code was
  modified by Myrmeon.
* **CDLA-Permissive-2.0.** `webpki-roots` 0.26.11 and 1.0.12 contain the Mozilla CA
  certificate-root data under the Community Data License Agreement – Permissive 2.0; the
  text and attribution notices are in `third-party/rust-native/webpki-roots-*/` and
  `third-party/canonical/CDLA-Permissive-2.0.txt`.
* **Unicode data.** Several `unicode-*` and text-processing crates use the Unicode-3.0
  licence; the text is in the crate directories and
  `third-party/canonical/Unicode-3.0.txt`.
* **Public-domain dedications.** Components under CC0-1.0, Unlicense, 0BSD or MIT-0 still
  have their licence text reproduced in the crate directory or canonical text set.
* **Microsoft WebView2Loader.** `desktop/Myrmeon.exe` statically embeds Microsoft's
  WebView2Loader (from the WebView2 SDK). Copyright (C) Microsoft Corporation. All rights
  reserved. It is redistributed under the 3-Clause BSD licence reproduced at
  `third-party/microsoft-webview2/`. The **WebView2 Runtime itself is not included** in this
  package; it is a Microsoft component installed and updated by Windows/Edge or by the user.
* `ring` 0.17.14 links code derived from BoringSSL, the `once_cell` project and the fiat
  crypto code; the corresponding upstream licence files are reproduced under
  `third-party/rust-native/ring-0.17.14/`.

## 4. Components installed separately by the user (not redistributed)

The following are **not** included in this package, are obtained by the user from their
publisher, and therefore carry no licence-text obligation for this distribution:

* **CPython 3.12 and the 54 pinned Python packages** in `mcp/requirements.lock.txt` /
  `ui/requirements.lock.txt` (installed with `pip` into the user's virtual environment).
  Licence summary: MIT 19, BSD-3-Clause 17, Apache-2.0 10, PSF-2.0 2, MIT-CMU 1, MIT-0 1,
  MPL-2.0 1 (`certifi`), LGPL-3.0-only 2 (`psycopg`, `psycopg-binary`), compound permissive
  (`numpy`). The LGPL/MPL packages run as separate installed libraries and are not
  redistributed with Myrmeon. The per-package list is in
  `third-party/python/PYTHON-DEPENDENCIES.md`; each project publishes its own licence text.
* **Microsoft Edge WebView2 Runtime** — required to run the desktop window; install/repair it
  from Microsoft if Windows does not already supply it.
* **Microsoft Visual C++ 2015–2022 x64 runtime** (`VCRUNTIME140.dll`) — the shipped native
  executables import this runtime library; UCRT DLLs are part of Windows. Install the
  official x64 Visual C++ Redistributable if it is absent.
* **PostgreSQL 16** and its client tools — installed separately by the user.

No third-party licence text needs to be shipped for these separate installations; their
licences are declared by their publishers.

## 5. Build-only components (not redistributed)

The release build uses the locked Rust build-dependency closure (build scripts, procedural
macros, code generators) and the pnpm/Vite/TypeScript/Babel build toolchain. These run only
on the build machine and are not present in this package, so no attribution is required for
them. The SBOM and the source lockfiles record them for reproducibility; the packaged
`third-party/LICENSES-INDEX.json` lists only redistributed components (build-only counts are
recorded in its summary for auditability).

## 6. SBOM is an inventory, not a licence notice

`sbom/sbom.cdx.json`, `sbom/sbom.components.json` and `sbom/cargo-metadata.json` are
dependency inventories generated from `cargo metadata` and the lockfiles. They record the
locked dependency closure (including crates for other target platforms and build-only
crates) and the licence expression declared by each package, but they are **not** a
third-party notice: they contain no licence texts, no copyright notices and no NOTICE
retention. Use `THIRD-PARTY-NOTICES.md` + `third-party/` for the licence notice, and the
SBOM for component identification.

## 7. Verification

`third-party/LICENSES-INDEX.json` records every redistributed component, its licence files
and their SHA-256 hashes. The packaged `scripts/smoke.ps1` verifies offline that the index
parses, that every referenced file exists with the recorded hash, and that the special
Apache/MPL/Microsoft materials are present. For a manual check:

```powershell
Get-Content .\third-party\LICENSES-INDEX.json -Raw | ConvertFrom-Json | Out-Null
Get-ChildItem .\third-party -Recurse -File | Measure-Object
```

## 8. Scope

This notice covers third-party components only. It does not change their licences and does
not grant rights that those licences do not grant. Where this notice summarises a licence,
the full text shipped in `third-party/` controls. If you redistribute this package, keep
`LICENSE`, `THIRD-PARTY-NOTICES.md` and the whole `third-party/` directory together.

<!--
Maintainer note: this file is generated/updated together with third-party/LICENSES-INDEX.json
by tools/collect_third_party_licenses.py. When Cargo.lock, desktop/pnpm-lock.yaml or the
Python requirement locks change, regenerate the bundle and refresh the counts above.
-->
