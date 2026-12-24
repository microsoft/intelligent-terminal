# Explicit-consent self-update

Status: implementation contract; authored before updater implementation.
Delivery baseline: `9c0bc48f38152fc9a37d2ae383e406755c171c71`.

## Goal and constraints

Offer a newer compatible release unobtrusively in the sidebar. Only an explicit
user action may download an installer, and only a second, explicit shutdown
confirmation may end running sessions. Dismissal lasts until the **app process**
exits, including across windows, layout changes, and late asynchronous results.
No new persisted user setting is needed.

The updater is **Rust**, separate from WTA and its agent processes. Native code
only connects the existing WinUI UI/lifecycle to a narrow C ABI. Research and
this checked-in specification precede implementation; tests must fail against
an unimplemented boundary before that boundary is implemented.

Never uninstall/reinstall to upgrade. Never force-terminate Terminal, WTA,
agents, shells, or unrelated package instances. Preserve the package identity,
settings, prompt customizations, hooks, and ordinary shutdown/layout persistence.
An ended terminal process is not a restorable live session; consent must say so.
Tests must not update, uninstall, deploy over, or close the regular installation.

## Research: actual product distribution

The baseline [`README`](../../README.md#installing-and-running-intelligent-terminal)
offers Microsoft Store, WinGet, and GitHub App Installer downloads. At research
time (2026-12-10), the official
[latest release](https://github.com/microsoft/intelligent-terminal/releases/tag/v0.3.3301)
is `v0.3.3301` (published 2026-12-01), containing
`Microsoft.IntelligentTerminal_0.3.3301.0_8wekyb3d8bbwe.msixbundle` and policy
templates, **not an EXE installer**. The multi-architecture MSIX bundle is the
installer for this channel; Windows chooses its applicable architecture.

Read-only inspection of that downloaded, signature-verified bundle established
an important distinction: its **bundle wrapper version is `3000.3.3301.0`**,
while all three application payload identities are **`0.3.3301.0`** (x64, x86,
arm64), requiring Windows.Desktop `10.0.19041.0`. Release selection and downgrade
checks compare the installed application with the applicable **payload** version,
not the wrapper's independent version. Do not reject the real installer merely
because wrapper and application versions differ.

The stable [manifest](../../src/cascadia/CascadiaPackage/Package.appxmanifest)
uses name `Microsoft.IntelligentTerminal` and Microsoft Corporation's publisher.
The [Dev manifest](../../src/cascadia/CascadiaPackage/Package-Dev.appxmanifest)
has a different identity and independent version. These are not interchangeable.

[`doc/building-installer.md`](../building-installer.md) also documents:

* A dev-signed MSIX ZIP. Its
  [`Install-Msix.ps1`](../../installer/Install-Msix.ps1) **removes** the existing
  package before adding the new one. Removal can delete package-private data.
  This script is not an update mechanism and must not be invoked here.
* A Rust [self-extracting bootstrap](../../installer/bootstrap/src/main.rs)
  for an unpackaged EXE. It runs `install.cmd` and
  `install-local-terminal.ps1`, targets a per-user Programs directory, and has
  different install metadata/PATH/shortcut semantics. Do not select that
  installer for a packaged installation.

Reuse Windows in-place package deployment, not either legacy installer script.
The existing [release build](../../build/pipelines/templates-v2/job-build-project.yml)
unpacks the package, signs constituents, then repacks it.
[The constituent signing list](../../build/config/esrp.build.batch.terminal_constituents.json)
must include the Rust DLL **and standalone EXE**. Local helper trust is relative
to the installed caller as specified below; package signing does not substitute
for validating an embedded signature when one is present.

### Channel policy

| Installation | Behavior |
|---|---|
| Stable official identity, no App Installer association, supported signed origin | Explicit opt-in installation of the official GitHub stable MSIX bundle, only to the same identity/publisher and a strictly newer compatible version. |
| Store origin | Same-family manual update is allowed only with a trusted Microsoft Store-signed bundle (Store EKU required). Do not alter Store registration, license, policy or automatic servicing. |
| Associated `.appinstaller` | Keep that association and existing update mechanism; do not replace its feed with GitHub. |
| Dev, Preview, Canary, loose/development registration, unpackaged, unknown origin/identity | Do not offer a stable GitHub install. Do not downgrade, change family, or guess an EXE. |

Use documented
[`GetStagedPackageOrigin`](https://learn.microsoft.com/en-us/windows/win32/api/appmodel/nf-appmodel-getstagedpackageorigin)
and
[`GetAppInstallerInfo`](https://learn.microsoft.com/en-us/uwp/api/windows.applicationmodel.package.getappinstallerinfo),
not the presence of files or
[`SignatureKind`](https://learn.microsoft.com/en-us/uwp/api/windows.applicationmodel.package.signaturekind)
as a claim about acquisition. Read-only inspection of the actual GitHub bundle
returned a valid timestamped Microsoft signature, issuer Microsoft Marketplace
CA G 026, with the Code Signing and Microsoft Store (`1.3.6.1.4.1.311.76.3.1`) extended key usages.
Excluding all Store-origin packages could therefore exclude the requested users.
The [documented update model](https://learn.microsoft.com/en-us/windows/msix/app-package-updates)
uses the same family (name + publisher), requires newer versions by default,
and retains OS servicing of Store apps after manual deployment. This design
performs a manual same-family update, not a feed/channel conversion.

The exact origin reported for a Store-signed GitHub sideload and continued Store
servicing have not been runtime-tested here. Windows Sandbox is unavailable, and
installing the actual family on the host would risk the regular installation.
Keep that proof limitation explicit. A valid Store EKU is artifact provenance,
not proof of original acquisition or a license/policy override. Unknown,
unsigned and developer origins remain excluded.

## Research: PowerToys is a reference, not the architecture

`Test-Path D:\PowerToys` returned false on this machine. No local checkout was
inspected. The following trace is from official `microsoft/PowerToys`, pinned at
[`2e554cc22c7801498aa486d6e0404ba1bc0b6583`](https://github.com/microsoft/PowerToys/tree/2e554cc22c7801498aa486d6e0404ba1bc0b6583):

1. [`get_github_version_info_async`](https://github.com/microsoft/PowerToys/blob/2e554cc22c7801498aa486d6e0404ba1bc0b6583/src/common/updating/updating.cpp#L46-L186)
   selects architecture/install-scope-specific EXE/MSI assets. Periodic checking
   can download before a user clicks.
2. Settings'
   [`UpdateNow`](https://github.com/microsoft/PowerToys/blob/2e554cc22c7801498aa486d6e0404ba1bc0b6583/src/settings-ui/Settings.UI/ViewModels/UpdateViewModel.cs#L338-L368)
   invokes `powertoys://update_now/`; the
   [runner](https://github.com/microsoft/PowerToys/blob/2e554cc22c7801498aa486d6e0404ba1bc0b6583/src/runner/main.cpp#L448-L464)
   starts `PowerToys.Update.exe -update_now`.
3. [`InstallNewVersionStage1`](https://github.com/microsoft/PowerToys/blob/2e554cc22c7801498aa486d6e0404ba1bc0b6583/src/Update/PowerToys.Update.cpp#L101-L230)
   backs up configuration, obtains the installer, copies its updater to a
   PID-named temp EXE, opens the tray process, sends `WM_CLOSE`, waits up to ten
   seconds, then starts the copy. The wait result does not gate continuation.
4. [Stage 2](https://github.com/microsoft/PowerToys/blob/2e554cc22c7801498aa486d6e0404ba1bc0b6583/src/Update/PowerToys.Update.cpp#L238-L405)
   verifies the installer, executes MSI or EXE (`/passive /norestart`), waits,
   and relaunches PowerToys after success.
   [Installer verification](https://github.com/microsoft/PowerToys/blob/2e554cc22c7801498aa486d6e0404ba1bc0b6583/src/common/updating/installer.cpp#L244-L314)
   denies write/delete sharing and checks Microsoft signer/product identity;
   revocation is cache-only and unknown revocation can be accepted.

Terminal adopts only the useful principle: an independent updater outside the
payload survives shutdown. It does **not** copy PowerToys' language, MSI/EXE
selection, pre-consent download, unchecked shutdown timeout, or post-shutdown
first trust check.

## UX and lifecycle

[Microsoft's InfoBar guidance](https://learn.microsoft.com/en-us/windows/apps/develop/ui/controls/infobar)
supports nonmodal, dismissible app-wide status and a call to action; it recommends
a ContentDialog when confirming an action the user must understand.

Place a compact informational InfoBar at the foot of the expanded sidebar:
**Update available**, **Install now**, and a named dismiss button. Do not steal
focus or show a startup modal. Use native theme/high-contrast brushes, wrapping
localized text, RTL layout, keyboard focus, and automation IDs. Collapsing/hiding
the sidebar hides the notice but does not dismiss it. Dismissing in any window
suppresses it in all current and future windows of that process.

Check once per process, in the background, after ordinary initialization. Only
release metadata is fetched automatically. Offline/rate-limit/malformed/no-newer/
unsupported results are quiet and never affect starting shells or agents.
Do not repeatedly poll, prompt, or persist dismissal.

**Install now** claims a single process-wide preparation operation; duplicate
clicks/windows cannot start competing updates. Download and validation occur
while sessions continue. The notice exposes a non-interactive preparing state.
Dismissal during preparation must prevent its late completion from reopening
the notice or asking to close sessions.

After preparation succeeds, show **Install update?** with a short warning that
Terminal will close and any running commands will stop.
Only when **Settings > Startup > When Terminal starts** opens the default profile,
ask **What should reopen when you start Terminal again?** using a compact selector.
Preselect **Restore window layout and content** when the selector appears.
Choosing to open a tab with the default profile, or canceling, leaves settings
unchanged. Confirming with either restore option displayed saves that startup
setting for future launches, not just the first launch after updating. Either
already-saved restore mode hides the selector.
The helper must be ready before Terminal saves the choice. A settings write failure leaves
Terminal running and prevents installation. A successful write supplies the
saved choice to ordinary quit directly so it does not depend on the settings
watcher. Quit attempts to save the window, tab, and pane layout; the second
mode also attempts to save terminal buffer content. Neither resumes running
shells or processes. If installation fails after a successful settings write,
the explicitly selected startup choice is still saved.
**Cancel** is the default. Escape, cancellation, dialog failure, window disposal,
helper startup failure, and trust failures leave sessions running. Retry remains
possible unless the user dismissed the notice. A preparation/startup error is
visible localized feedback saying sessions were not closed, not a silent failure.
This confirmation is required
even if the ordinary `confirmOnClose` setting is disabled.

Only after explicit confirmation and a successful external-helper ready
handshake may the UI commit to shutdown and raise the existing quit event.
Do not create a second shutdown mechanism or silently bypass layout persistence.
No automatic relaunch is required. Deployment failure is recorded in the
package-private cache for diagnostics; do not claim that shutdown implies install
success. Other processes holding the package may prevent deployment; never use
`ForceApplicationShutdown` to fix that.

## Layers and interfaces

### Before

```mermaid
flowchart LR
    About["Native About dialog (availability check only)"] --> Existing["Windows Store / App Installer availability"]
    User["User outside the app"] --> Browser["GitHub release download"]
    Browser --> Bundle["MSIX bundle"] --> Installer["Windows package installer"]
```

There is no existing GitHub self-update owner or external handoff. The About
dialog's install action is commented out; its availability check is not an
installer. This proposal leaves that ordinary check intact.

### After

```mermaid
flowchart LR
    UI["Existing native sidebar / ContentDialog / normal quit"]
    ABI["Versioned C ABI: opaque session, status codes, caller-owned text"]
    Core["Rust policy + orchestration"]
    OS["Rust Windows adapters: WinHTTP, trust, files, process, package deployment"]
    Helper["Standalone Rust updater copied outside payload"]
    UI --> ABI --> Core --> OS
    Core --> Helper
    Helper --> OS
```

The native owner is one process-lifetime shared UI session. It owns the ABI
session, presentation state and observer notifications; windows hold weak UI
subscriptions, not independent checking/dismissal lifetimes.
Each Rust context is one workflow: the first preparation consumes the checked
context; cancellation/failure discards it. A retry creates and checks a new
context rather than reusing a terminal cancelled context. The process-wide
notice policy still permits only one attempt at a time.

Use a small independent Cargo crate, not WTA: the update must not initialize ACP,
agent pools, hooks, terminals, settings writers, or the coordinator. Produce an
`rlib` for shared/tested policy, a `cdylib` for the native ABI, and a standalone
EXE linking the same Rust code. The copied EXE must not depend on DLLs inside the
installed payload; verify its dependencies and release size.

The C ABI owns no UI or native-window handles. Its opaque session is owned by a
native RAII wrapper and used serially on background threads. It offers:

* `check`: discover eligibility/latest release and expose a display version;
* `prepare`: download, lock, verify and retain the accepted candidate;
* `start`: launch the verified external copy and wait for an explicit ready result;
* `commit`: make shutdown intentional immediately before the existing quit event;
* `cancel`/`destroy`: cancel uncommitted work and release handles.

Use explicit status codes, a fixed ABI version, caller-sized UTF-8 output, and
no allocator ownership across the boundary. Catch Rust unwinding at exported
boundaries; no panic/exception may cross FFI. Input URLs, expected publishers,
and package identities are not configurable through the ABI.

The pure Rust core represents versions as four bounded numeric components;
selects exactly one stable official bundle; rejects draft/prerelease releases,
missing/ambiguous assets, stale versions, arbitrary hosts/repos and identity
mismatches, including applicable payload architecture and OS `MinVersion` before
shutdown. Query the official latest release during checking and revalidate
selection before preparation. GitHub hashes/HTTPS are transport evidence, not a
replacement for trusted signatures.

Concrete side effects sit behind narrow test seams: metadata/download, trusted
artifact verification, launch/handshake/wait, and package deployment. Add traits
only at those boundaries actually faked by tests. A forged boolean such as
`signature_valid=true` is not production trust verification.

## Trusted artifacts and handoff

Use package-private cache paths, following the existing
[`runtime_paths` split](../../tools/wta/src/runtime_paths.rs): updates belong in
`LocalCache\Local\IntelligentTerminal`, never settings/session `LocalState` or a
shared predictable temp executable. The installed library resolves the cache
before copying; the unpackaged external copy must not guess another package.
Create a fresh unique staging directory, reject reparse points, and pin relevant
path ancestors without delete sharing so path-based consumers cannot be redirected.

At directory creation, establish a protected DACL granting access to the current
token's user and SYSTEM, together with an inheritable no-write-up mandatory
label matching that token's integrity level; verify the opened directory's
descriptor before writing artifacts. Helper process-creation attributes apply
Microsoft-signed-only image loading, prefer System32, and reject remote or
low-integrity images before imports execute. These controls are token-relative;
they do not establish that an elevated packaged-parent launch has been tested.

Before any copied-updater launch or installer invocation:

1. Open the **actual copied EXE** and downloaded bundle for read, denying
   write/delete sharing. Use these held handles for trust/identity checks.
2. Keep **local helper trust separate from downloaded installer trust**:
   * Derive the caller's signature state from the actual running process image,
     opened and identity-locked, never a setting or command-line assertion.
     States are genuinely unsigned, valid trusted code-signing signature, or
     invalid/untrusted/error. Invalid states always fail closed.
   * For a signed caller, require the bundled source and copied helper to have
     valid signatures from the **same leaf signing certificate**, compared by
     SHA-256 of DER, not publisher text or a hardcoded Microsoft signer.
     Different signing certificates (including certificate rotation) require a
     coherently signed caller/helper build; do not silently widen this rule.
   * For a genuinely unsigned caller, permit its own bundled unsigned helper
     or a valid-signed bundled helper. Invalid/untrusted helper signatures are
     never treated as unsigned. Product-name resources alone confer no trust.
   * An unsigned classification requires both the Windows no-signature result
     and an independently well-formed PE with no certificate table and no
     installed catalog signature. Malformed certificate tables, unsupported
     catalog-only signatures, revocation/network/provider errors and bad digests
     must not fall through to unsigned.
   * Preserve source-root/file identity, exact copied SHA-256, locked staging,
     reparse rejection and creation-time isolation. Revalidate the caller before
     launch. Before Ready, the external helper derives caller trust again from
     its **exact inherited parent process handle** and checks its own locked
     executing image; no serialized `unsigned=true` permission is accepted.
     Drop all installed-image validation handles before Ready so servicing
     cannot be blocked by those handles.
   * The **downloaded release bundle still requires** successful Windows trusted
     Authenticode, code-signing policy and the expected Microsoft publisher
     (plus Store EKU for Store origin). An unsigned local caller does not relax
     this, permit an arbitrary Internet installer, or change channel eligibility.
     Never trust a subject string alone, swallow revocation errors or import
     certificates.
3. Check helper product identity as well as the relative signer rule; check bundle manifest name,
   publisher and applicable payload version/OS against the selected release and
   installed family through Windows Appx packaging APIs. Store-origin updates
   additionally require the validated signer's Microsoft Store EKU.
4. Keep file/path guards alive through helper creation and deployment reading
   the bundle. Recheck in the external helper using its inherited handles.
   A closed validation handle followed by reopening a pathname is not sufficient.

Use a restricted inherited-handle list, not named globally discoverable control
files or PID polling. Pass the exact parent process synchronization handle,
read-only artifact/path guards, and commit/cancel/ready control handles.
The copy validates its inputs and signals ready before the native app can quit.
Readiness also requires that the external process has **no package identity**
(`GetCurrentPackageFullName` returns `APPMODEL_ERROR_NO_PACKAGE`), so it cannot
keep the installed package in use. An external executable path alone does not
establish that property. The launcher must account for the packaged parent's
desktop-app runtime policy; the documented
[`PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)
distinguishes policies affecting the created process from policies affecting its
descendants. Fail before shutdown if the copy still has package identity.
Do not pass installed-payload source handles into the helper: retain only the
external artifacts and their path guards after checking/copying the source.
It deploys only after **both commit and actual parent exit**, within a bounded
wait; parent death without commitment, cancellation, invalid handles, timeout or
handshake failure means no installation. A committed session's destructor must
not accidentally cancel the accepted update during shutdown. The existing
WindowEmperor path can terminate the process without CRT teardown: correctness
must depend on explicit commitment and kernel handles, never destructor execution.

Invoke the downloaded bundle using
[`PackageManager.AddPackageAsync`](https://learn.microsoft.com/en-us/uwp/api/windows.management.deployment.packagemanager.addpackageasync)
with `DeploymentOptions::None`; await and inspect the real deployment result.
This is the bundle's in-place installer path, not shelling out to an unsigned
PowerShell script. Retain normal Windows policy/dependency failures. Never call
RemovePackage/Remove-AppxPackage, import trust, or force another app to stop.

```mermaid
sequenceDiagram
    actor User
    participant UI as Native sidebar + ordinary quit
    participant Rust as Installed Rust update library
    participant GH as Official GitHub release
    participant Copy as External Rust updater
    participant OS as Windows package deployment
    UI->>Rust: check (background, once/process)
    Rust->>GH: latest stable metadata
    Rust-->>UI: compatible newer version or no offer
    User->>UI: Install now
    UI->>Rust: prepare
    Rust->>GH: revalidate latest; download bundle
    Rust->>Rust: copy helper outside payload; lock paths/files; verify both
    Rust-->>UI: prepared, sessions still running
    UI->>User: Close all windows/sessions and install? (Cancel default)
    alt Cancel, dismissal, or preparation failure
        UI->>Rust: cancel/destroy
        Note over UI,OS: No shutdown and no installation
    else Explicit confirmation
        UI->>Rust: start
        Rust->>Copy: verified launch + restricted inherited handles
        Copy->>Copy: validate inherited artifacts and guards
        Copy-->>Rust: ready
        Rust-->>UI: ready
        UI->>Rust: commit
        UI->>UI: existing quit event; ordinary persistence; process exits
        Copy->>Copy: require committed + exact parent handle signaled
        Copy->>OS: AddPackageAsync(downloaded bundle, None)
        OS-->>Copy: actual success/error
        Copy->>Copy: record outcome; release guards; best-effort cleanup
    end
```

## TDD and acceptance evidence

Record each red command/result before implementing its boundary, then green and
refactor results. Do not describe a test added after working code as TDD.

| ID | Test-first boundary and decisive oracle |
|---|---|
| U1 | Eligibility matrix: same stable family only; Store origin additionally requires Store-signed bundle; AppInstaller/dev/preview/unpackaged/unknown never converted. |
| U2 | Strict numeric versions and stable asset selection; real differing wrapper/payload version accepted; malformed, old/equal, ambiguous, wrong architecture/product/repo or unsupported OS minimum rejected. |
| U3 | Process-wide notice state: late check/download cannot undo dismissal; new window/layout does not reset it; only one preparation. |
| U4 | Preparation failures never call quit, commit or deployment. Default-profile startup shows the compact selector with layout and content preselected; either saved restore mode hides it. Choosing a fresh tab or canceling never writes. Confirmed restore choices save before normal shutdown, and a failed settings write never commits or quits. |
| U5 | Both artifact trust calls required before start. Local helper matrix: signed/matching succeeds, signed/different or unsigned fails; unsigned caller/own unsigned or valid-signed helper succeeds; invalid/untrusted caller or helper always fails. Product/source-root/digest/replacement controls remain required. Downloaded unsigned/wrong-signer/product/modified/truncated bundles remain rejected. |
| U6 | Real Windows adapter negative controls: file replacement, write, rename and ancestor redirection attempts fail or are detected. |
| U7 | Real isolated child orchestration: commit alone does not deploy; abrupt exit alone does not deploy; commit plus normal or abrupt exit does; cancel/timeout/failed ready never deploy. |
| U8 | Deployment seam receives exactly the selected bundle, same family, no removal/force flags; failures are not reported as success. |
| U9 | C ABI buffer/version/ownership/error/cancel behavior; external EXE has no installed-payload DLL dependency. |
| U10 | Fresh XAML/native/package build; isolated sidebar consent/dismissal/keyboard/theme/RTL evidence; no regular package replaced. |

Unit fakes establish ordering, not real signature validity or Windows servicing.
Test adapters may use isolated memory certificate stores/custom chain engines,
but production must use Windows trust; never add a production bypass flag or
globally trust a fixture certificate. Use the genuine downloaded official bundle
as an additional positive trust/identity control if available. A locally unsigned
helper is accepted only for its genuinely unsigned installed caller under the
same production policy, not by a test bypass. A signed caller still requires a
valid matching helper signer. Full update is additionally bound to installer
trust, family/channel eligibility and actual servicing acceptance, not something
a fake can certify.

### Legitimate isolated full-flow proof

The existing private TestHost/Dev worktree identities are deliberately ineligible
for the stable feed. They can prove UI interaction and unsigned local helper
trust, but replacing their manifests with the stable identity or accepting the
stable installer for a private family is not an update test.

The production-exact route is an approved normally installed stable-family
candidate baseline in a disposable Windows VM/profile, strictly below the
genuine latest release, with no AppInstaller association and eligible origin.
Then use the unmodified official feed/bundle and actual consent, Ready, commit,
parent exit and in-place servicing. Package signing/distribution authorization
and that disposable environment remain prerequisites, independently of embedded
caller/helper signing. Do not deploy this baseline over the regular installation.

A separate private-channel equivalent would need a deliberately nonshipping
identity/feed profile and two legitimately signed versions of the same private
package, consistently enforced by both parent and helper. None exists today;
do not silently introduce such a profile or weaken production trust to create
an apparent positive. Component orchestration is not full package servicing.

Run Rust tests with the explicit Windows target; direct all build/test artifacts
to the owned worktree's `Generated Files`. Run formatting and requirement-shaped
builds, independent applicable risk/security/accessibility/localization review,
and bounded fork review. Refresh affected proof after fixes and single-squash
integration. Publish the brief template-preserving official PR without merging.
Disclose missing signed-release, actual replacement, runtime UX or channel-origin
proof precisely; do not call orchestration tests a production update.
