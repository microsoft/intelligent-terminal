# Opt-in automatic updates

Dependent on #1493 at `60a9a45e582140d6965f073e41d09ae7552ac5b7`.
This is the follow-up design, not evidence that native servicing has run.

## Contract

Startup Settings adds **Automatically install updates**. The first-time
settings initializer seeds On only for a newly provisioned package user with
no prior product data or Windows Terminal migration inputs. Existing,
upgrading, imported, reset, and ambiguous users without a saved choice stay
Off. Saved `true` and `false` remain authoritative. The ordinary sidebar check and manual
confirmation stay available. Closing the notice is not an opt-out. Turning
the setting off invalidates pending automatic work.

The initializer checks settings and state before the existing first-time setup
can reset them. An empty file is prior state, not a missing file. Package
registration and original `LocalState` creation must corroborate fresh
provisioning; unknown or mismatched metadata is a veto, not an enrollment
signal. In particular, the package data root and `LocalState` must have the
same creation time, within five seconds after Windows records installation.
Windows reports the last update as an installation time too, so it is only
corroborating evidence; retained state always vetoes enrollment. This can
leave new users Off if the platform cannot establish their provenance.
The loader rechecks the settings directory under the existing state lock and
atomically creates `settings.json` without replacing a file that has appeared
in the meantime. A failed write does not leave the setting On in memory.
The built-in settings reset does not re-enroll and retains a saved choice.
If duplicate settings keys prevent that choice from being carried over safely,
the reset leaves the files unchanged rather than deleting or promoting it.

Rust still acts only on a persisted literal root `true`. It does not infer a
cohort, inherit consent, or interpret a check-only preference as installation
consent. The model and schema fallback remain false.

The automatic producer and manual preparation serialize payload staging and
reuse a matching, reverified download. Cache state does not grant consent
or gate the manual confirmation. A deliberate manual install still uses the
same confirmation and restore choice in both toggle states.

Reuse the Rust updater in `installer/updater`. WinUI owns editing and
localizing the setting. The Win32 entry point calls Rust before creating
`WindowEmperor`, which covers normal, new-window and headless/COM invocations
without interpreting their intentions. Never infer cold start from visible
windows, UI state, elapsed time or a parent PID. Never quit an existing host
or use forced package deployment.

```mermaid
sequenceDiagram
    actor User
    participant T as Terminal / Settings
    participant R as Rust updater DLL
    participant S as Package-private stage
    participant H as Verified external helper
    participant W as Windows package deployment
    User->>T: Save a choice, or start a verified fresh installation
    T->>R: Background check and prepare
    R->>R: Apply existing eligibility and verify bundle and helper
    R->>S: Publish verified stage only if still opted in
    Note over T: Normal work and normal shutdown; dismissal only hides notice
    User->>T: Fresh launch with original invocation
    T->>R: Enter before WindowEmperor
    R->>R: Serialize decision; check live host processes and persisted consent
    alt Busy, opt-out, ineligible or uncertain
        R-->>T: Continue original startup
    else Sole launch with trusted, newer stage
        R->>S: Atomically consume the pending attempt
        R->>H: Trusted handoff with exact startup context
        H-->>R: Verified and ready
        T-->>H: Bootstrap exits naturally, without opening sessions
        H->>H: Recheck live processes, consent and installed identity
        H->>W: In-place AddPackageAsync, no force flags
        W-->>H: Success or failure
        H->>T: Relay the original invocation once to registered Terminal
    end
```

## Coordination and failure rules

* Serialize the early decision and any helper transaction separately from
  Terminal's command forwarding mutex. The helper owns a machine-wide
  servicing lease before it signals Ready and retains it through replay,
  including after the bootstrap exits. Include other sessions and elevations
  when checking live host processes. Retain the exact bootstrap process
  handle for handoff. A concurrent launch may conservatively suppress the
  attempt; serialization must never make two launches both eligible. If an
  older or racing process cannot participate, Windows non-forced deployment
  is the final veto. Unknown process identity or enumeration fails closed.
* The pending record is not trust evidence. Reopen protected files, bind them
  to the registered installation and the checked version, reverify origin,
  publisher, signature and payload, and hold the existing staging locks.
  Persist only after verification and atomically consume the launch claim
  between Ready and the committed handoff. A failed preflight leaves the
  stage retryable. Invalid or stale entries cannot authorize handoff.
  The manual one-shot engine and its startup-restore choice are unchanged.
* Do not read or write the restore preference in the automatic updater.
  Forward the original argument string, working directory, environment and
  show mode; let normal Terminal startup apply the saved preference. Prove
  that the registered launch target is the same family. If the relaunch
  mechanism cannot be established, do not hand off. Failure before handoff
  continues in the current process. After handoff, the helper attempts one
  launch of the registered version even if deployment fails. An expired
  shutdown deadline denies deployment, but the committed helper still waits
  for the exact bootstrap to exit before replay. Automatic deployment requests
  cancellation on timeout and allows a short settlement interval. A consumed
  stage prevents the replay from requesting the same update again.

## Proof

Write focused failing tests before each implementation slice. Keep production
policy intact: unit tests substitute dependencies only at test boundaries,
and isolated process tests exercise the real synchronization primitives.
In particular test missing/false/invalid consent, unverified/stale artifacts,
opt-out between staging and startup, active/headless instances, concurrent
launches, one-shot success and failure replay, and existing manual checks.
Use a private worktree Dev package for the Settings persistence and annotated
capture; its ineligibility is a negative control, not a way to exercise
production servicing. Test actual package installation only in an authorized
isolated environment, never against the user's installed Terminal.
