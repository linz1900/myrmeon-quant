# Python callbacks in Windows operator Workers

In the standard desktop the personal callback profile under ConfigRoot/personal/callbacks pins the desktop environment's base Python executable, the packaged host and SDK, and the user-selected strategy by digest. A sealed deployment keeps its own configured interpreter. An Agent proposal supplies a contract and digest only. Confirming a proposal never downloads or installs its dependencies.

A Python strategy in `LIVE_CONTROLLED` or `LIVE` runs only through the restricted Windows launcher. A failed isolation check stops the attempt. Worker never switches to an ordinary Python process to recover from this failure.

Use an approved, direct CPython 3.12 executable. The operator profile's `python` field must contain its absolute path. The interpreter, standard library, runtime DLLs and dependencies must already be readable by the restricted token and protected from modification by untrusted users. A launcher that starts another Python process, including some Windows virtual environment launchers, cannot work with the child-process restriction. A private user-only Python installation can also fail. Keep the operator directory and credential storage private.

## What the Worker does

1. On the first event Worker reads the operator profile. The strategy supplies the declared name, version, inputs, outputs and SHA-256. Worker locates the source under `strategies/<sha256>.py` and checks its digest.
2. Worker creates a restricted primary token with low integrity. It marks the user and Administrators SIDs as deny-only, requests `DISABLE_MAX_PRIVILEGE` and restricts access to the Everyone, built-in Users and Restricted Code SIDs. It launches the interpreter suspended, checks the restricted token, user SID attributes, restricting SID list and integrity level, then resumes it. This requires no changes to existing ACLs, user accounts or machine policy.
3. The child inherits two protocol pipes, a null stderr handle and read-only handles to the SDK, host and source. The environment supplied at launch contains only `SystemRoot` and `WINDIR`. A process creation policy prohibits child processes. The host verifies the first request and hashes the bytes it compiles. No strategy code is supplied by the event stream.
4. A callback failure, an invalid reply or a five-second exchange timeout ends the session. Worker will not automatically restart the callback or resubmit the event. In-memory Python state lasts only for that child process.

## Scope

This protects access to private files whose ACLs grant access only to the operator and SYSTEM. The child still shares the operator's sign-in session. It can read files available to shared groups and may access network resources. This launcher does not enforce a network policy or a complete sandbox. Use reviewed code, a trusted interpreter and trusted installed packages. Source hashing covers the strategy file alone.

Paper requires its own callback root and uses an ordinary local Python process. A Paper session cannot be reused for operator events. The offline Replay SDK runs callbacks in the calling Python process. Keep both research environments separate from the operator profile.

## Verify with local fixtures

From the source checkout's `native` directory, run the following in a normal Windows development session with cached build dependencies. Substitute a direct interpreter installed for the machine. Both test variables are required to exercise all six cases. A restricted outer sandbox may prevent creation of the child or loading of its DLLs.

```powershell
$env:MYRMEON_TEST_PYTHON = 'C:\Program Files\Python312\python.exe'
$env:MYRMEON_TEST_ISOLATED_PYTHON = $env:MYRMEON_TEST_PYTHON
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,interval --lib python_worker
```

The tests create temporary profiles and synthetic data. The Windows isolation case invokes the restricted callback twice and expects both responses to confirm that opening a temporary user-private fixture raised `PermissionError`. Use a private Windows temporary directory for this check. The remaining cases exercise state, timeout, source mismatch, invalid results, component-plan decisions and separation of Paper from operator requests. No venue, credential catalogue or running operator workspace is needed.

## Worker readiness

After installation and recovery, Worker pins the external artifact and
creates the process before announcing READY. This does not invoke a trial
decision or claim that the callback will handle its first event successfully.
If recovery already invoked the callback, Worker keeps the same session.
Changed source bytes fail startup without automatic retry. After startup,
an optional bounded Supervisor policy can restart a failed Worker subject
to the existing recovery checks. It cannot retry an uncertain order.

## Standalone Rust

The standalone Windows strategy uses the same restricted operator process
launcher with only the three standard handles. It receives no Python source
or SDK handles. The Worker opens a digest-named executable for reading and
denies write and delete sharing through launch. Research Replay and Paper
use trusted staged programs without this operator restriction. The executable
digest does not attest system libraries or block network access. Only run
trusted artifacts. The contract file picker never compiles or executes code.

## Reviewed shared PAPER recovery

The bounded [fill history profile](custom-strategies.md#recovering-reviewed-paper-fill-history) pins the Python source, host and SDK or the installed Rust Worker and staged executable. The ordinary PAPER trust assumptions for the interpreter and workspace still apply. Recovery checks the projected state and the original Journal cursor. It cannot roll back third-party side effects. Changes to the callback or a failed handoff keep the subscriber stopped. This policy confers no personal trading permission.
