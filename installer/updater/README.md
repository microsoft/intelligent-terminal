# Intelligent Terminal updater

The [self-update specification](../../doc/specs/self-update.md) defines consent,
channel and trust policy. This crate is independent of WTA. It produces the
installed `terminal_update.dll` C ABI and the standalone `TerminalUpdater.exe`.
Native code only adapts the ABI to the existing UI and normal quit path.

The packaging project imports `TerminalUpdate.targets`; both Rust artifacts
are in the explicit ESRP constituent signing list. Helper trust follows the
actual installed caller: a signed caller requires a valid matching signing
certificate; a genuinely unsigned caller may use its own unsigned or valid-signed
bundled helper. Invalid/untrusted signatures never count as unsigned. Product,
source-root, copied-digest and locked-file checks remain mandatory.
This does not make Dev/private identities eligible for the stable feed:
downloaded bundles still require trusted Microsoft signing and the matching
stable family, newer version and applicable origin policy. Package signing and
embedded-executable signing are separate checks.

## Build and isolated tests

Run from the repository root, using an installed Windows SDK/MSVC toolchain:

```powershell
$env:CARGO_TARGET_DIR = "$PWD\Generated Files\TerminalUpdate\cargo"
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo build --locked --release --target x86_64-pc-windows-msvc --manifest-path installer\updater\Cargo.toml
cargo test --locked --target x86_64-pc-windows-msvc --manifest-path installer\updater\Cargo.toml
```

Tests create files only under the repository's `Generated Files`. They exercise
real Windows trust rejection, file/ancestor locks and junction rejection, real
Appx readers with generated **never-installed** packages, and isolated exact-handle
parent/helper processes including abrupt exits. Deployment is replaced only at
the test seam; tests never update a real app or import certificates. The generic
trust controls use signed Windows SDK SignTool and a trusted, differently signed
Git executable (`ITU_WRONG_SIGNER` can specify that test fixture's path).

For the separately downloaded official v0.3.3301 bundle:

```powershell
$env:ITU_OFFICIAL_BUNDLE = "<absolute path to the official msixbundle>"
cargo test --locked --target x86_64-pc-windows-msvc --manifest-path installer\updater\Cargo.toml --test windows_requirements u2_u5_official -- --ignored
```

This verifies trusted Store-signing and actual payload identity, not installation.
Its wrapper version is `3000.3.3301.0`, independently of payload `0.3.3301.0`.
Run the bundle fixture test on `i686-pc-windows-msvc` too when validating a
32-bit updater on 64-bit Windows: payload selection must use the native OS
architecture, not the helper's emulated architecture.

After building the cdylib, its actual exported ABI and context ownership can
also be exercised without checking releases or preparing an update:

```powershell
$env:ITU_TEST_LIBRARY = "$env:CARGO_TARGET_DIR\x86_64-pc-windows-msvc\release\terminal_update.dll"
cargo test --locked --target x86_64-pc-windows-msvc --manifest-path installer\updater\Cargo.toml --test abi_library -- --ignored
```

Use the matching target/path to repeat on x86.

## Handoff and limits

`start` verifies readiness synchronously; `commit` is separate and must occur
only after the final quit acceptance. Destruction cancels uncommitted work, but
commit survives abrupt parent exit without relying on CRT destruction.
Each context is one workflow: recreate/check a new client for an explicit retry
after cancellation or failure; do not reuse a cancelled context.
Only exact synchronization/file/directory handles are explicitly inherited.
The helper proves it has **no package identity** before ready, and inherits no
installed-payload file handles. Original-source digest binding and independent
copied-helper trust are both required.

Normal package deployment uses `DeploymentOptions::None`; another process,
missing dependency, Windows policy, or license can still prevent installation.
No uninstall, downgrade/force flag, feed change, certificate installation,
process-name termination or automatic relaunch is used. Outcome diagnostics
remain in the unique package-private cache staging directory. A later
preparation checks up to 32 entries for completed attempts or interrupted
attempts at least one hour old. It only removes known files from private
attempt directories that it can lock, and never sweeps active attempts.

Jobs that allow breakaway are escaped when needed. A restrictive host-owned job
may remain inherited; exact-parent-exit survival is tested, but the updater
cannot override an external job owner's later decision to terminate that job.
Actual packaged-parent breakaway, full servicing and continued Store servicing
need a disposable eligible installation and legitimate same-family release
artifacts; unit tests do not establish those guarantees. An unsigned local
helper is not itself a blocker for a genuinely unsigned caller.

ARM64 cross-builds also require the MSVC ARM64 toolset/CRT, not just the Rust
target. The CI dependency-prefetch step includes this crate before the native
package build so its locked dependencies are available in offline build phases.

## Pre-loader and staging boundary

A copied executable's imported DLLs load **before** its `main`, trust checks or
Ready handshake. Existing-file locks do not prevent planting a new sibling DLL.
The launcher therefore supplies
[`PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY`](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)
at process creation: prefer System32, require Microsoft-signed DLL images,
and reject remote/low-label images. A `main`-time DLL-search change is not a
replacement for these pre-loader controls. Unsupported policy fails launch
before shutdown; there is no unsigned-DLL fallback. This imported-DLL mitigation
is separate from the caller-relative executable trust policy.

Unique stage creation passes its full security descriptor directly to
[`CreateDirectoryW`](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createdirectoryw):
a **protected** DACL granting only current-token user and SYSTEM full access,
plus an inheritable no-write-up mandatory label at the **current process token**
integrity level. It does not inherit a previously created cache root's weaker
permissions or label. After opening a no-delete/reparse-safe directory guard,
the engine reads back owner, protected DACL and mandatory-label ACL and compares
them with the intended descriptor before creating any payload/descriptor file.
This rejects a lower-integrity replacement in the create/open interval.

The regression tests compile a harmless Rust `version.dll` fixture and show
that a normal probe actually imports it before `main` and accepts a second
unsigned image; the hardened launcher instead resolves System32's version DLL
and rejects the unsigned image. The test exercises loader behavior, not a flag
getter. It never invokes a real update.

```powershell
cargo test --locked --target x86_64-pc-windows-msvc --manifest-path installer\updater\Cargo.toml --test loader_isolation
cargo test --locked --target x86_64-pc-windows-msvc --manifest-path installer\updater\Cargo.toml --test loader_isolation u6_actual_low -- --ignored --nocapture
```

The second, separately run control creates only a **restricted lower-integrity
copy** of its own token. On the verified Medium host, the actual Low child can
write an existing permissive/Low root but cannot plant a file in the new
Medium stage (`true false LW`). It requests no elevation, UAC, certificate trust
or privilege adjustment. High-parent behavior is derived from the same
token-relative descriptor policy, not claimed as an elevated runtime proof.
Signed product-helper launch/real servicing still require release acceptance.
