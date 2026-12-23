// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

const FALLBACK_VERSION: &str = "1.6.2";
const FALLBACK_RELEASE: &str = "1.6.2-5702762789470208";
const OWNER_FILE: &str = ".intelligent-terminal-acp.json";
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 1200 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const INSTALL_LOCK_TIMEOUT: Duration = Duration::from_secs(240);
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    WindowsX64,
    WindowsArm64,
    LinuxX64,
    LinuxArm64,
}

impl Platform {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x86_64",
            Self::WindowsArm64 => "windows-aarch64",
            Self::LinuxX64 => "linux-x86_64",
            Self::LinuxArm64 => "linux-aarch64",
        }
    }

    fn archive_url(self) -> String {
        let artifact = match self {
            Self::WindowsX64 => "windows-x64/cli_windows_x64.exe",
            Self::WindowsArm64 => "windows-arm/cli_windows_arm64.exe",
            Self::LinuxX64 => "linux-x64/cli_linux_x64.tar.gz",
            Self::LinuxArm64 => "linux-arm/cli_linux_arm64.tar.gz",
        };
        format!("https://storage.googleapis.com/antigravity-public/antigravity-cli/{FALLBACK_RELEASE}/{artifact}")
    }

    fn archive_sha256(self) -> &'static str {
        match self {
            Self::WindowsX64 => "3f01a04dff7563f0d88090016de55a3efcbc30fce91b129b0e74565474eb1054",
            Self::WindowsArm64 => {
                "ca742caff430143c711c7d8742351ec5a40683a6160f6b9649d47fb36ccc8e3e"
            }
            Self::LinuxX64 => "5d27b2b25f8a142815bf412d9a0bbde5e0cba4839f04616e6032f142b190736a",
            Self::LinuxArm64 => "857296f25ea145a2f435690a67bb9b5ffabcf1d6d9841be3d03a3a0cd0b25a69",
        }
    }

    fn executable(self) -> &'static str {
        match self {
            Self::WindowsX64 | Self::WindowsArm64 => "agy.exe",
            Self::LinuxX64 | Self::LinuxArm64 => "antigravity",
        }
    }

    fn is_windows(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::WindowsArm64)
    }
}

pub(crate) fn host_platform() -> Result<Platform> {
    match std::env::consts::ARCH {
        "x86_64" => Ok(Platform::WindowsX64),
        "aarch64" => Ok(Platform::WindowsArm64),
        architecture => bail!("Antigravity ACP does not provide a Windows {architecture} archive"),
    }
}

fn installation_root() -> Result<PathBuf> {
    crate::runtime_paths::intelligent_terminal_local_root()
        .map(|root| root.join("agents").join("antigravity-acp"))
        .context("the Antigravity ACP installation cache is unavailable")
}

fn platform_directory(root: &Path, platform: Platform) -> PathBuf {
    root.join(FALLBACK_VERSION).join(platform.id())
}

#[derive(Debug, Deserialize, Serialize)]
struct InstalledFile {
    name: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Ownership {
    agent: String,
    version: String,
    platform: String,
    archive_sha256: String,
    files: Vec<InstalledFile>,
}

fn read_ownership(directory: &Path, platform: Platform) -> Result<Ownership> {
    let metadata = fs::symlink_metadata(directory.join(OWNER_FILE))
        .context("inspect ACP installation ownership")?;
    ensure!(
        metadata.is_file()
            && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && metadata.len() <= 8192,
        "ACP installation ownership is not a regular bounded file"
    );
    let manifest: Ownership = serde_json::from_slice(
        &fs::read(directory.join(OWNER_FILE)).context("read ACP installation ownership")?,
    )
    .context("parse ACP installation ownership")?;
    ensure!(
        manifest.agent == crate::agent_registry::ANTIGRAVITY_AGENT_ID
            && manifest.version == FALLBACK_VERSION
            && manifest.platform == platform.id()
            && manifest.archive_sha256 == platform.archive_sha256()
            && manifest.files.len() == 1,
        "the ACP installation directory is not owned by this installer"
    );
    let entry = &manifest.files[0];
    ensure!(
        entry.name == platform.executable()
            && entry.sha256.len() == 64
            && entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            && entry.bytes > 0,
        "ACP installation ownership does not describe the expected executable"
    );
    Ok(manifest)
}

fn managed_executable_present(directory: &Path, platform: Platform) -> bool {
    if !fs::symlink_metadata(directory).is_ok_and(|metadata| {
        metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    }) {
        return false;
    }
    let Ok(ownership) = read_ownership(directory, platform) else {
        return false;
    };
    ownership.files.iter().all(|entry| {
        fs::symlink_metadata(directory.join(&entry.name)).is_ok_and(|metadata| {
            metadata.is_file()
                && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && metadata.len() == entry.bytes
        })
    })
}

pub(crate) fn managed_host_executable() -> Option<PathBuf> {
    let platform = host_platform().ok()?;
    let directory = platform_directory(&installation_root().ok()?, platform);
    managed_executable_present(&directory, platform).then(|| directory.join(platform.executable()))
}

async fn acquire_lock(root: &Path) -> Result<File> {
    tokio::fs::create_dir_all(root)
        .await
        .context("create the ACP installation cache")?;
    let path = root.join("install.lock");
    let deadline = tokio::time::Instant::now() + INSTALL_LOCK_TIMEOUT;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(&path)
        {
            Ok(file) => return Ok(file),
            Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
                ensure!(
                    tokio::time::Instant::now() < deadline,
                    "another Antigravity ACP installation is still running"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(error) => return Err(error).context("open the ACP installation lock"),
        }
    }
}

async fn download_archive(platform: Platform, destination: &Path) -> Result<()> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 3
                && attempt.url().scheme() == "https"
                && attempt.url().host_str() == Some("storage.googleapis.com")
                && attempt
                    .url()
                    .path()
                    .starts_with("/antigravity-public/antigravity-cli/")
            {
                attempt.follow()
            } else {
                attempt.error("ACP download left the trusted vendor origin")
            }
        }))
        .build()
        .context("create the ACP download client")?;
    let response = client
        .get(platform.archive_url())
        .send()
        .await
        .context("download the official Antigravity ACP archive")?
        .error_for_status()
        .context("the ACP archive download was rejected")?;
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= MAX_ARCHIVE_BYTES),
        "the ACP archive exceeds the download limit"
    );
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .await
        .context("create the staged ACP archive")?;
    let mut stream = response.bytes_stream();
    let mut hash = Sha256::new();
    let mut received = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("read the ACP archive download")?;
        received += chunk.len() as u64;
        ensure!(
            received <= MAX_ARCHIVE_BYTES,
            "the ACP archive exceeds the download limit"
        );
        hash.update(&chunk);
        output
            .write_all(&chunk)
            .await
            .context("write the ACP archive")?;
    }
    output.sync_all().await.context("flush the ACP archive")?;
    ensure!(
        format!("{:x}", hash.finalize()) == platform.archive_sha256(),
        "the ACP archive does not match its pinned SHA-256"
    );
    Ok(())
}

fn stage_executable(archive: &Path, directory: &Path, platform: Platform) -> Result<Ownership> {
    let name = platform.executable();
    let input = File::open(archive).context("open the verified ACP download")?;
    let file = if platform.is_windows() {
        write_executable(input, directory, name)?
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(input));
        let mut entries = tar.entries().context("open the ACP tar archive")?;
        let entry = entries.next().context("the ACP archive is empty")??;
        ensure!(
            entry.path()?.as_ref() == Path::new(name) && entry.header().entry_type().is_file(),
            "the ACP archive does not contain the expected regular executable"
        );
        let declared_size = entry.size();
        let file = write_executable(entry, directory, name)?;
        ensure!(
            file.bytes == declared_size,
            "the ACP executable was truncated"
        );
        ensure!(
            entries.next().is_none(),
            "the ACP archive contains unexpected entries"
        );
        file
    };
    Ok(Ownership {
        agent: crate::agent_registry::ANTIGRAVITY_AGENT_ID.to_string(),
        version: FALLBACK_VERSION.to_string(),
        platform: platform.id().to_string(),
        archive_sha256: platform.archive_sha256().to_string(),
        files: vec![file],
    })
}

fn write_executable(mut input: impl Read, directory: &Path, name: &str) -> Result<InstalledFile> {
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))
        .context("create the staged ACP executable")?;
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = input.read(&mut buffer).context("read the ACP executable")?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        ensure!(
            bytes <= MAX_EXPANDED_BYTES,
            "the ACP executable exceeds its size limit"
        );
        output.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
    }
    ensure!(bytes > 0, "the ACP executable is empty");
    output.sync_all()?;
    Ok(InstalledFile {
        name: name.to_string(),
        bytes,
        sha256: format!("{:x}", hash.finalize()),
    })
}

async fn verify_windows_signatures(directory: &Path, platform: Platform) -> Result<()> {
    if !platform.is_windows() {
        return Ok(());
    }
    let powershell = crate::agent_check::find_exe("powershell")
        .context("Windows PowerShell is required to verify the ACP publisher")?;
    let mut command = signature_verification_command(&powershell, directory, platform)?;
    let result = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .context("ACP publisher verification timed out")?
        .context("start ACP publisher verification")?;
    ensure!(
        result.status.success(),
        "ACP publisher verification failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

fn signature_verification_command(
    powershell: &str,
    directory: &Path,
    platform: Platform,
) -> Result<tokio::process::Command> {
    let script = r#"
$ErrorActionPreference = 'Stop'
$paths = $env:WTA_ACP_SIGNATURE_PATHS | ConvertFrom-Json
foreach ($path in $paths) {
    $signature = Get-AuthenticodeSignature -LiteralPath $path
    if ($signature.Status -ne 'Valid' -or
        $signature.SignerCertificate.Subject -notmatch '(?:^|,\s*)O=Google LLC(?:,|$)') {
        throw 'The Antigravity ACP executable does not have a valid Google LLC signature.'
    }
}
"#;
    let paths = [directory.join(platform.executable())];
    let mut command = tokio::process::Command::new(powershell);
    command
        // PowerShell 7 module paths can break Windows PowerShell's security module.
        .env_remove("PSModulePath")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("WTA_ACP_SIGNATURE_PATHS", serde_json::to_string(&paths)?)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    Ok(command)
}

fn check_owned_destination(directory: &Path, platform: Platform) -> Result<()> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect the ACP installation destination"),
    };
    ensure!(
        metadata.is_dir() && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "the ACP installation destination is a link, not an owned directory"
    );
    read_ownership(directory, platform)?;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        ensure!(
            name == OWNER_FILE || name == platform.executable(),
            "the ACP installation directory contains user-owned files"
        );
        ensure!(
            entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
                && entry.file_type()?.is_file(),
            "the ACP installation directory contains an unexpected file type"
        );
    }
    Ok(())
}

fn activate_stage(stage: &Path, target: &Path, platform: Platform) -> Result<()> {
    let parent = target.parent().context("ACP installation has no parent")?;
    let backup = parent.join(format!(".previous-{}", uuid::Uuid::new_v4()));
    let replaced = target.exists();
    if replaced {
        check_owned_destination(target, platform)?;
        fs::rename(target, &backup).context("preserve the owned partial ACP install")?;
    }
    if let Err(error) = fs::rename(stage, target) {
        if replaced {
            fs::rename(&backup, target)
                .context("restore the previous ACP installation after activation failure")?;
        }
        return Err(error).context("activate the verified ACP installation");
    }
    if replaced {
        check_owned_destination(&backup, platform)?;
        fs::remove_dir_all(&backup).context("remove the replaced owned ACP installation")?;
    }
    Ok(())
}

async fn install_distribution(root: &Path, platform: Platform) -> Result<PathBuf> {
    let _lock = acquire_lock(root).await?;
    let target = platform_directory(root, platform);
    if managed_executable_present(&target, platform) {
        return Ok(target);
    }
    check_owned_destination(&target, platform)?;
    let parent = target.parent().context("ACP installation has no parent")?;
    tokio::fs::create_dir_all(parent).await?;
    let stage = parent.join(format!(".stage-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir(&stage).await?;
    let result: Result<PathBuf> = async {
        tracing::info!(target: "agent_install", agent = "antigravity", platform = platform.id(), version = FALLBACK_VERSION, "downloading verified ACP fallback");
        let archive = stage.join("download");
        download_archive(platform, &archive).await?;
        let extract_dir = stage.clone();
        let ownership = tokio::task::spawn_blocking(move || {
            stage_executable(&archive, &extract_dir, platform)
        })
        .await
        .context("ACP archive extraction task failed")??;
        verify_windows_signatures(&stage, platform).await?;
        tokio::fs::remove_file(stage.join("download")).await?;
        tokio::fs::write(stage.join(OWNER_FILE), serde_json::to_vec(&ownership)?).await?;
        let activation_stage = stage.clone();
        let activation_target = target.clone();
        let activation_lock = _lock;
        // Keep the preserve/activate/restore transaction running if its async caller is cancelled.
        tokio::task::spawn_blocking(move || {
            let _lock = activation_lock;
            activate_stage(&activation_stage, &activation_target, platform)
        })
        .await
        .context("ACP installation activation task failed")??;
        tracing::info!(target: "agent_install", agent = "antigravity", platform = platform.id(), version = FALLBACK_VERSION, "ACP fallback installation completed");
        Ok(target.clone())
    }
    .await;
    if stage.exists() {
        tokio::fs::remove_dir_all(&stage)
            .await
            .context("clean the owned ACP installation staging directory")?;
    }
    result
}

pub(crate) async fn ensure_host() -> Result<PathBuf> {
    if let Some(path) =
        crate::agent_check::find_acp_exe(crate::agent_registry::ANTIGRAVITY_AGENT_ID)
    {
        return Ok(PathBuf::from(path));
    }
    let platform = host_platform()?;
    let directory = install_distribution(&installation_root()?, platform).await?;
    Ok(directory.join(platform.executable()))
}

pub(crate) fn wsl_cache_setup() -> String {
    let Ok(root) = installation_root() else {
        return "printf '%s\\n' 'The Antigravity ACP cache is unavailable.' >&2; exit 1"
            .to_string();
    };
    let namespace = format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()));
    format!(
        "case $(uname -m) in x86_64) wta_platform=linux-x86_64; \
         wta_digest={} ;; aarch64|arm64) wta_platform=linux-aarch64; \
         wta_digest={} ;; *) wta_platform=unsupported; wta_digest= ;; esac; \
         wta_acp_root=\"${{XDG_DATA_HOME:-$HOME/.local/share}}/intelligent-terminal/acp/{}/antigravity-acp/{FALLBACK_VERSION}/$wta_platform\"; \
         wta_acp_owner=\"IntelligentTerminal Antigravity ACP {FALLBACK_VERSION} $wta_platform $wta_digest\"",
        Platform::LinuxX64.archive_sha256(),
        Platform::LinuxArm64.archive_sha256(),
        &namespace[..namespace.len().min(16)]
    )
}

pub(crate) fn wsl_cached_server_fallback() -> String {
    // Compose after wsl_installed_cli_resolution_script, which defines the selectors.
    format!(
        "if [ -z \"$resolved\" ]; then {}; \
         if [ \"$wta_platform\" != unsupported ]; then \
         wta_select_owned_acp \"$wta_acp_root\" \"$wta_acp_owner\" || :; fi; fi",
        wsl_cache_setup()
    )
}

pub(crate) fn wsl_server_resolution_script() -> String {
    format!(
        "{}; {}",
        wsl_installed_cli_resolution_script(),
        wsl_cached_server_fallback()
    )
}

// A rejected candidate is unavailable; an indeterminate check stops lookup.
// Keep trailing newlines until path validation, and don't infer mount type from its location.
const WSL_NATIVE_ACP_SELECTION_FUNCTION: &str = "\
    wta_select_native_acp() { \
    local native filesystem; \
    [ -f \"$1\" ] && [ -x \"$1\" ] || return 1; \
    if ! native=$(readlink -en -- \"$1\" && printf '.'); then \
    printf '%s\\n' 'Cannot canonicalize the Antigravity ACP executable.' >&2; exit 1; fi; \
    native=${native%.}; \
    case \"$native\" in *$'\\n'*|*$'\\r'*) return 1 ;; /*) ;; *) return 1 ;; esac; \
    [ -f \"$native\" ] && [ -x \"$native\" ] || return 1; \
    if ! filesystem=$(findmnt -n -o FSTYPE -T \"$native\"); then \
    printf '%s\\n' 'Cannot identify the Antigravity ACP executable filesystem.' >&2; exit 1; fi; \
    case \"$filesystem\" in drvfs|9p) return 1 ;; ''|*[!a-zA-Z0-9._-]*) \
    printf '%s\\n' 'Cannot identify the Antigravity ACP executable filesystem.' >&2; exit 1 ;; esac; \
    resolved=\"$native\"; \
    }";

fn wsl_owned_acp_selection_function() -> String {
    format!(
        "wta_select_owned_acp() {{ \
         local marker; [ -f \"$1/{OWNER_FILE}\" ] || return 1; \
         if ! marker=$(cat -- \"$1/{OWNER_FILE}\"); then \
         printf '%s\\n' 'Cannot read the Antigravity ACP ownership marker.' >&2; exit 1; fi; \
         [ \"$marker\" = \"$2\" ] || return 1; \
         wta_select_native_acp \"$1/antigravity\"; }}"
    )
}

pub(crate) fn wsl_installed_cli_resolution_script() -> String {
    format!(
        "{WSL_NATIVE_ACP_SELECTION_FUNCTION}; {}; resolved=; \
         for candidate in agy antigravity; do \
         while IFS= read -r entry; do \
         if wta_select_native_acp \"$entry\"; then break 2; fi; \
         done < <(type -aP \"$candidate\" 2>/dev/null || true); done",
        wsl_owned_acp_selection_function()
    )
}

fn wsl_activated_cli_resolution_script(directory: &str, owner: &str) -> String {
    let q = crate::coordinator::sh_quote;
    format!(
        "{WSL_NATIVE_ACP_SELECTION_FUNCTION}; {}; resolved=; wta_select_owned_acp {} {} || :",
        wsl_owned_acp_selection_function(),
        q(directory),
        q(owner)
    )
}

async fn wsl_command(distro: &str, script: &str) -> Result<tokio::process::Command> {
    ensure!(
        crate::agent_source::is_safe_wsl_distro_name(distro),
        "the Antigravity ACP WSL source is invalid"
    );
    let mut command = tokio::process::Command::new("wsl.exe");
    command
        .args([
            "-d",
            distro,
            "--exec",
            "bash",
            "--noprofile",
            "--norc",
            "-c",
        ])
        .arg(format!(
            "bash -lc {} 3>&1 >/dev/null",
            crate::coordinator::sh_quote(&format!("exec 1>&3 3>&-; {script}"))
        ))
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    Ok(command)
}

pub(crate) async fn run_wsl_script(distro: &str, script: &str) -> Result<String> {
    let mut command = wsl_command(distro, script).await?;
    command.stdin(std::process::Stdio::null());
    let result = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .context("Antigravity ACP WSL setup timed out")?
        .context("start Antigravity ACP WSL setup")?;
    ensure!(
        result.status.success(),
        "Antigravity ACP WSL setup failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    String::from_utf8(result.stdout).context("WSL setup returned invalid UTF-8")
}

async fn find_wsl_cli(distro: &str, resolution: &str) -> Result<Option<String>> {
    let output = run_wsl_script(
        distro,
        &format!("{resolution}; printf '%s\\n' \"$resolved\""),
    )
    .await?;
    let path = output.trim_end_matches(['\n', '\r']);
    ensure!(
        path.is_empty() || (path.starts_with('/') && !path.contains(['\n', '\r', '\0'])),
        "Antigravity CLI lookup did not report a single native executable path"
    );
    Ok((!path.is_empty()).then(|| path.to_string()))
}

pub(crate) async fn find_wsl_installed_cli(distro: &str) -> Result<Option<String>> {
    find_wsl_cli(distro, &wsl_installed_cli_resolution_script()).await
}

pub(crate) async fn find_wsl_acp_cli(distro: &str) -> Result<Option<String>> {
    find_wsl_cli(distro, &wsl_server_resolution_script()).await
}

fn parse_wsl_install_target(text: &str) -> Result<(Platform, String, String)> {
    let mut lines = text
        .lines()
        .skip_while(|line| *line != "__WTA_ACP_TARGET__");
    ensure!(
        lines.next().is_some(),
        "WSL setup did not report its installation target"
    );
    let platform = match lines.next() {
        Some("linux-x86_64") => Platform::LinuxX64,
        Some("linux-aarch64") => Platform::LinuxArm64,
        _ => bail!("Antigravity ACP does not support this WSL architecture"),
    };
    let directory = lines
        .next()
        .context("WSL setup omitted its target directory")?;
    let owner = lines
        .next()
        .context("WSL setup omitted its ownership identity")?;
    ensure!(
        directory.starts_with('/')
            && !directory.starts_with("/mnt/")
            && !directory.contains('\0')
            && lines.next() == Some("__WTA_ACP_TARGET_END__"),
        "Antigravity ACP must be installed in the selected user's native Linux filesystem"
    );
    Ok((platform, directory.to_string(), owner.to_string()))
}

async fn transfer_wsl_file(distro: &str, local: &Path, destination: &str) -> Result<()> {
    let script = format!(
        "set -eu; umask 077; cat > {}; chmod 700 {}",
        crate::coordinator::sh_quote(destination),
        crate::coordinator::sh_quote(destination)
    );
    let mut command = wsl_command(distro, &script).await?;
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .context("start the selected WSL ACP file transfer")?;
    let transfer = async {
        let mut input = tokio::fs::File::open(local).await?;
        let mut output = child
            .stdin
            .take()
            .context("WSL ACP transfer has no input pipe")?;
        tokio::io::copy(&mut input, &mut output).await?;
        output.shutdown().await?;
        drop(output);
        child
            .wait_with_output()
            .await
            .context("wait for the WSL ACP transfer")
    };
    let result = tokio::time::timeout(DOWNLOAD_TIMEOUT, transfer)
        .await
        .context("WSL ACP file transfer timed out")?
        .context("transfer the ACP file to the selected WSL user")?;
    ensure!(
        result.status.success(),
        "the selected WSL ACP transfer failed: {}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

fn wsl_activation_script(
    ownership: &Ownership,
    directory: &str,
    stage: &str,
    owner: &str,
    backup: &str,
) -> String {
    let q = crate::coordinator::sh_quote;
    let target = q(directory);
    let marker = q(&format!("{directory}/{OWNER_FILE}"));
    let marker_value = q(owner);
    let verify = ownership
        .files
        .iter()
        .map(|file| {
            format!(
                "[ \"$(sha256sum -- {} | cut -d ' ' -f 1)\" = {} ]",
                q(&format!("{stage}/{}", file.name)),
                q(&file.sha256)
            )
        })
        .collect::<Vec<_>>()
        .join(" && ");
    // A failed early AND-list check does not stop Bash with set -e.
    format!(
        "set -eu; if ! {{ {verify}; }}; then \
         printf '%s\\n' 'ACP file checksum verification failed.' >&2; exit 1; fi; \
         printf '%s\\n' {marker_value} > {}/{}; \
         if [ -e {target} ] || [ -L {target} ]; then \
         if [ ! -d {target} ] || [ -L {target} ] || [ ! -f {marker} ] || \
         [ -L {marker} ] || [ \"$(cat {marker})\" != {marker_value} ]; then \
         printf '%s\\n' 'Refusing to replace an unowned ACP directory.' >&2; exit 1; fi; \
         for f in {target}/* {target}/.[!.]* {target}/..?*; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; \
         case \"${{f##*/}}\" in antigravity|{OWNER_FILE}) ;; \
         *) printf '%s\\n' 'The ACP directory contains user-owned files.' >&2; exit 1 ;; esac; \
         [ -f \"$f\" ] && [ ! -L \"$f\" ]; done; mv {} {}; fi; \
         if ! mv {} {}; then if [ -d {} ]; then mv {} {}; fi; exit 1; fi; \
         if [ -d {} ]; then rm -f -- {}/antigravity {}/{}; rmdir {}; fi",
        q(stage),
        OWNER_FILE,
        q(directory),
        q(backup),
        q(stage),
        q(directory),
        q(backup),
        q(backup),
        q(directory),
        q(backup),
        q(backup),
        q(backup),
        OWNER_FILE,
        q(backup)
    )
}

pub(crate) async fn ensure_wsl(distro: &str) -> Result<String> {
    ensure!(
        crate::agent_source::is_safe_wsl_distro_name(distro),
        "the Antigravity ACP WSL source is invalid"
    );
    if let Some(path) = find_wsl_acp_cli(distro).await? {
        return Ok(path);
    }
    let script = format!(
        "set -eu; {}; \
         printf '__WTA_ACP_TARGET__\\n%s\\n%s\\n%s\\n__WTA_ACP_TARGET_END__\\n' \
         \"$wta_platform\" \"$wta_acp_root\" \"$wta_acp_owner\"",
        wsl_cache_setup()
    );
    let target = run_wsl_script(distro, &script).await?;
    let (platform, directory, owner) = parse_wsl_install_target(&target)?;
    let root = installation_root()?;
    let source_key = format!(
        "{:x}",
        Sha256::digest(format!("{}\0{directory}", distro.to_ascii_lowercase()).as_bytes())
    );
    let _source_lock = acquire_lock(&root.join(format!("wsl-{}", &source_key[..16]))).await?;
    if let Some(path) = find_wsl_acp_cli(distro).await? {
        return Ok(path);
    }
    let extracted = install_distribution(&root, platform).await?;
    let ownership = read_ownership(&extracted, platform)?;
    let parent = directory
        .rsplit_once('/')
        .context("WSL ACP target has no parent")?
        .0;
    let stage_name = format!("{parent}/.stage-{}", uuid::Uuid::new_v4());
    let q = crate::coordinator::sh_quote;
    run_wsl_script(
        distro,
        &format!(
            "set -eu; umask 077; mkdir -p {}; \
             if [ -L {} ] || {{ [ -e {} ] && {{ [ ! -f {}/{} ] || [ \"$(cat {}/{})\" != {} ]; }}; }}; then \
             printf '%s\\n' 'Refusing to replace an unowned ACP directory.' >&2; exit 1; fi; \
             mkdir {}",
            q(parent), q(&directory), q(&directory), q(&directory), OWNER_FILE,
            q(&directory), OWNER_FILE, q(&owner), q(&stage_name)
        ),
    )
    .await?;
    let result: Result<String> = async {
        let name = platform.executable();
        transfer_wsl_file(
            distro,
            &extracted.join(name),
            &format!("{stage_name}/{name}"),
        )
        .await?;
        let backup = format!("{parent}/.previous-{}", uuid::Uuid::new_v4());
        run_wsl_script(
            distro,
            &wsl_activation_script(&ownership, &directory, &stage_name, &owner, &backup),
        )
        .await?;
        find_wsl_cli(
            distro,
            &wsl_activated_cli_resolution_script(&directory, &owner),
        )
        .await?
        .context("The activated Antigravity ACP fallback is not an owned native Linux executable")
    }
    .await;
    let cleanup = run_wsl_script(
        distro,
        &format!(
            "if [ -d {} ]; then rm -f -- {}/antigravity {}/{}; rmdir {}; fi",
            q(&stage_name),
            q(&stage_name),
            q(&stage_name),
            OWNER_FILE,
            q(&stage_name)
        ),
    )
    .await;
    match (result, cleanup) {
        (Ok(path), Ok(_)) => Ok(path),
        (Err(error), Ok(_)) => Err(error),
        (Ok(_), Err(error)) => Err(error).context("clean the owned WSL ACP stage"),
        (Err(error), Err(cleanup)) => {
            Err(error).context(format!("WSL ACP stage cleanup also failed: {cleanup:#}"))
        }
    }
}

#[derive(Debug)]
pub(crate) struct PreparedCli {
    pub executable: String,
    pub launch_command: String,
}

fn launch_args_from_help(help: &str) -> Result<&'static [&'static str]> {
    // Older releases already spoke ACP through `agy acp`, but did not
    // necessarily support the registry's newer per-session flag.
    let mut lines = help.lines().map(str::trim).filter(|line| !line.is_empty());
    let usage = lines.by_ref().find_map(|line| {
        line.strip_prefix("Usage:")
            .or_else(|| line.strip_prefix("usage:"))
            .map(str::trim)
    });
    let usage = match usage {
        Some("") => lines.next(),
        line => line,
    };
    ensure!(
        usage.is_some_and(|usage| usage.split_whitespace().any(|token| token == "acp")),
        "the installed Antigravity CLI did not advertise an ACP subcommand; update it and try again"
    );
    let worker_flag = help.lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|flag| flag == "--process-per-session")
    });
    Ok(if worker_flag {
        &["acp", "--process-per-session"]
    } else {
        &["acp"]
    })
}

async fn probe_cli_help(
    executable: &str,
    source: &crate::agent_source::AgentSource,
) -> Result<String> {
    let mut command = match source {
        crate::agent_source::AgentSource::Host => {
            let mut command = tokio::process::Command::new(executable);
            command.args(["acp", "--help"]);
            #[cfg(windows)]
            command.creation_flags(0x0800_0000);
            command
        }
        crate::agent_source::AgentSource::Wsl { distro } => {
            wsl_command(
                distro,
                &format!(
                    "exec timeout 8s {} acp --help",
                    crate::coordinator::sh_quote(executable)
                ),
            )
            .await?
        }
    };
    command
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(10), command.output())
        .await
        .context("the installed Antigravity CLI did not report ACP options in time")?
        .context("query ACP options from the installed Antigravity CLI")?;
    ensure!(
        output.status.success(),
        "the installed Antigravity CLI could not report ACP options; update it and try again"
    );
    Ok(format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

pub(crate) async fn prepare(
    agent_command: &str,
    agent_id: Option<&str>,
    source: &crate::agent_source::AgentSource,
) -> Result<Option<PreparedCli>> {
    let id =
        agent_id.unwrap_or_else(|| crate::agent_registry::resolve_agent_id_from_cmd(agent_command));
    if crate::agent_registry::lookup_profile_by_id(id).id
        != crate::agent_registry::ANTIGRAVITY_AGENT_ID
    {
        return Ok(None);
    }
    let parts = crate::coordinator::split_windows_commandline(agent_command);
    let builtin_server = match source {
        crate::agent_source::AgentSource::Host => parts.first().is_some_and(|program| {
            program.eq_ignore_ascii_case("agy.exe")
                || program.eq_ignore_ascii_case("agy_acp_server.exe")
        }),
        crate::agent_source::AgentSource::Wsl { .. } => parts.first().is_some_and(|program| {
            matches!(program.as_str(), "antigravity" | "agy_acp_server.par")
        }),
    };
    // Explicit paths and wrappers retain their existing installation and launch handling.
    if !builtin_server {
        return Ok(None);
    }
    let executable = match source {
        crate::agent_source::AgentSource::Host => {
            ensure_host().await?.to_string_lossy().into_owned()
        }
        crate::agent_source::AgentSource::Wsl { distro } => ensure_wsl(distro).await?,
    };
    // Use the very executable that advertised these arguments. Do not resolve
    // it again at spawn or retry a failing installed CLI with the managed pin.
    let help = probe_cli_help(&executable, source).await?;
    let args = launch_args_from_help(&help)?;
    let mut tokens = Vec::with_capacity(args.len() + 1);
    tokens.push(executable.as_str());
    tokens.extend(args.iter().copied());
    let launch_command = crate::coordinator::join_windows_commandline(&tokens);
    Ok(Some(PreparedCli {
        executable,
        launch_command,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_bash() -> &'static str {
        [
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
        ]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .expect("the shell regression requires Git for Windows Bash")
    }

    #[test]
    fn acp_arguments_follow_the_installed_clis_advertised_options() {
        assert_eq!(
            launch_args_from_help(
                "Usage: agy.exe acp [flags]\n  --process-per-session  Start a worker"
            )
            .unwrap(),
            ["acp", "--process-per-session"]
        );
        assert_eq!(
            launch_args_from_help("Usage:\n  agy acp [flags]\n  --stdio  Stdio transport").unwrap(),
            ["acp"]
        );
        assert!(launch_args_from_help("Usage: agy [command]\nCommands:\n  install").is_err());
    }

    #[test]
    fn wsl_activation_preserves_an_unowned_destination_created_after_staging() {
        let root = fixture();
        let stage = root.join("stage");
        let target = root.join("target");
        fs::create_dir(&stage).unwrap();
        let platform = Platform::LinuxX64;
        let archive = distribution(&root, platform, &[platform.executable()]);
        let ownership = stage_executable(&archive, &stage, platform).unwrap();
        fs::create_dir(&target).unwrap();
        let script =
            wsl_activation_script(&ownership, "target", "stage", "fixture-owned", "backup");
        let output = std::process::Command::new(fixture_bash())
            .args([
                "--noprofile",
                "--norc",
                "-c",
                &format!("export PATH=/usr/bin:/bin:$PATH; {script}"),
            ])
            .current_dir(&root)
            .output()
            .unwrap();
        let preserved = target.is_dir()
            && fs::read_dir(&target).unwrap().next().is_none()
            && !root.join("backup").exists();
        fs::remove_dir_all(root).unwrap();
        assert!(!output.status.success());
        assert!(preserved, "unowned destination changed: {output:?}");
    }

    fn check_wsl_activation_checksum(corrupt: bool) {
        for existing in [false, true] {
            let root = fixture();
            let stage = root.join("stage");
            let target = root.join("target");
            fs::create_dir(&stage).unwrap();
            let files = [Platform::LinuxX64.executable()];
            let expected: [&[u8]; 1] = [b"verified server"];
            let previous: [&[u8]; 1] = [b"previous server"];
            let ownership = Ownership {
                agent: "antigravity".into(),
                version: FALLBACK_VERSION.into(),
                platform: Platform::LinuxX64.id().into(),
                archive_sha256: Platform::LinuxX64.archive_sha256().into(),
                files: files
                    .iter()
                    .zip(expected)
                    .map(|(name, content)| InstalledFile {
                        name: (*name).into(),
                        bytes: content.len() as u64,
                        sha256: format!("{:x}", Sha256::digest(content)),
                    })
                    .collect(),
            };
            for (name, content) in files.iter().zip(expected) {
                fs::write(stage.join(name), content).unwrap();
            }
            if corrupt {
                fs::write(stage.join(files[0]), b"changed after transfer").unwrap();
            }
            if existing {
                fs::create_dir(&target).unwrap();
                for (name, content) in files.iter().zip(previous) {
                    fs::write(target.join(name), content).unwrap();
                }
                fs::write(target.join(OWNER_FILE), "fixture-owned\n").unwrap();
            }
            let script =
                wsl_activation_script(&ownership, "target", "stage", "fixture-owned", "backup");
            let output = std::process::Command::new(fixture_bash())
                .args([
                    "--noprofile",
                    "--norc",
                    "-c",
                    &format!("export PATH=/usr/bin:/bin:$PATH; {script}"),
                ])
                .current_dir(&root)
                .output()
                .unwrap();
            let target_files = target.is_dir().then(|| {
                files
                    .iter()
                    .map(|name| fs::read(target.join(name)).unwrap())
                    .collect::<Vec<_>>()
            });
            let owner = target
                .is_dir()
                .then(|| fs::read(target.join(OWNER_FILE)).unwrap());
            let stage_marked_owned = stage.join(OWNER_FILE).exists();
            let stage_exists = stage.exists();
            let backup_exists = root.join("backup").exists();
            fs::remove_dir_all(root).unwrap();
            if corrupt {
                assert!(
                    !output.status.success(),
                    "a mismatched checksum must stop activation (existing={existing}): {output:?}"
                );
                assert!(
                    !stage_marked_owned,
                    "failed verification must not publish ownership"
                );
                assert!(stage_exists, "failed verification must not move the stage");
                assert!(
                    !backup_exists,
                    "failed verification must not move the previous target"
                );
                assert_eq!(
                    target_files,
                    existing.then(|| previous
                        .iter()
                        .map(|content| content.to_vec())
                        .collect::<Vec<_>>()),
                    "the previous installation must remain unchanged"
                );
                assert_eq!(owner, existing.then(|| b"fixture-owned\n".to_vec()));
            } else {
                assert!(
                    output.status.success(),
                    "valid activation failed: {output:?}"
                );
                assert_eq!(
                    target_files,
                    Some(
                        expected
                            .iter()
                            .map(|content| content.to_vec())
                            .collect::<Vec<_>>()
                    )
                );
                assert_eq!(owner, Some(b"fixture-owned\n".to_vec()));
                assert!(!stage_exists);
                assert!(!backup_exists);
            }
        }
    }

    #[test]
    fn wsl_activation_rejects_file_checksum_mismatch() {
        check_wsl_activation_checksum(true);
    }

    #[test]
    fn wsl_activation_accepts_only_a_verified_executable() {
        check_wsl_activation_checksum(false);
    }

    #[test]
    fn wsl_resolution_requires_a_native_canonical_executable() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!(".wta-acp-resolution-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let setup = wsl_cache_setup();
        let resolve = wsl_server_resolution_script();
        let activated = wsl_activated_cli_resolution_script("activated/../activated", "fixture");
        let script = format!(
            "set -eu; export PATH=/usr/bin:/bin; export XDG_DATA_HOME=\"$PWD/cache/../cache\"; \
             {setup}; cache_suffix=${{wta_acp_root#\"$XDG_DATA_HOME\"}}; \
             mkdir -p \"$PWD/cache\" \"$wta_acp_root\" \"$PWD/installed\" \"$PWD/foreign\" activated; \
             printf '%s\\n' \"$wta_acp_owner\" > \"$wta_acp_root/{OWNER_FILE}\"; \
             printf '#!/bin/sh\\n# fixture only\\n' > \"$wta_acp_root/antigravity\"; \
             cp \"$wta_acp_root/antigravity\" \"$PWD/installed/agy\"; \
             cp \"$wta_acp_root/antigravity\" \"$PWD/foreign/agy\"; \
             cp \"$wta_acp_root/antigravity\" activated/antigravity; \
             printf '%s\\n' fixture > activated/{OWNER_FILE}; \
             chmod +x \"$wta_acp_root/antigravity\" \"$PWD/installed/agy\" \"$PWD/foreign/agy\" activated/antigravity; \
             findmnt() {{ case \"$5\" in */foreign/*) echo drvfs ;; */cache/*|*/activated/*) echo \"$fixture_fs\" ;; *) echo ext4 ;; esac; }}; \
             fixture_fs=ext4; \
             {resolve}; [ \"$resolved\" = \"$PWD/cache$cache_suffix/antigravity\" ]; \
             {activated}; [ \"$resolved\" = \"$PWD/activated/antigravity\" ]; \
             fixture_fs=9p; \
             {resolve}; [ -z \"$resolved\" ]; \
             {activated}; [ -z \"$resolved\" ]; \
             fixture_fs=; \
             if ( {resolve}; ); then exit 1; fi; \
             if ( {activated}; ); then exit 1; fi; \
             export PATH=\"$PWD/foreign:$PWD/installed:$PATH\"; \
             {resolve}; [ \"$resolved\" = \"$PWD/installed/agy\" ]"
        );
        fs::write(root.join("resolution.sh"), script).unwrap();
        let result = std::process::Command::new(fixture_bash())
            .args(["--noprofile", "--norc", "-x", "./resolution.sh"])
            .current_dir(&root)
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(result.status.success(), "{result:?}");
    }

    fn fixture() -> PathBuf {
        let root = std::env::temp_dir().join(format!("wta-acp-archive-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        root
    }

    const FIXTURE_BYTES: &[u8] = b"synthetic ACP file, never executed";

    fn distribution(root: &Path, platform: Platform, names: &[&str]) -> PathBuf {
        let path = root.join("fixture-download");
        if platform.is_windows() {
            fs::write(&path, FIXTURE_BYTES).unwrap();
        } else {
            let encoder =
                flate2::write::GzEncoder::new(File::create(&path).unwrap(), Default::default());
            let mut writer = tar::Builder::new(encoder);
            for name in names {
                let mut header = tar::Header::new_gnu();
                header.set_mode(0o755);
                header.set_size(FIXTURE_BYTES.len() as u64);
                header.set_cksum();
                writer
                    .append_data(&mut header, name, FIXTURE_BYTES)
                    .unwrap();
            }
            writer.into_inner().unwrap().finish().unwrap();
        }
        path
    }

    #[test]
    fn registry_distributions_stage_one_executable_on_all_platforms() {
        for platform in [
            Platform::WindowsX64,
            Platform::WindowsArm64,
            Platform::LinuxX64,
            Platform::LinuxArm64,
        ] {
            let root = fixture();
            let archive = distribution(&root, platform, &[platform.executable()]);
            let stage = root.join("stage");
            fs::create_dir(&stage).unwrap();
            let ownership = stage_executable(&archive, &stage, platform).unwrap();
            assert_eq!(ownership.files.len(), 1);
            assert_eq!(
                fs::read(stage.join(platform.executable())).unwrap(),
                FIXTURE_BYTES
            );
            assert_eq!(fs::read_dir(&stage).unwrap().count(), 1);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn archive_extraction_preserves_existing_destination_file() {
        let root = fixture();
        let platform = Platform::WindowsX64;
        let archive = distribution(&root, platform, &[]);
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join(platform.executable()), b"existing file").unwrap();
        assert!(stage_executable(&archive, &stage, platform).is_err());
        assert_eq!(
            fs::read(stage.join(platform.executable())).unwrap(),
            b"existing file"
        );
        assert_eq!(fs::read_dir(&stage).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn executable_is_not_launch_ready_until_ownership_is_committed() {
        let root = fixture();
        let platform = Platform::WindowsX64;
        let archive = distribution(&root, platform, &[]);
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        let ownership = stage_executable(&archive, &stage, platform).unwrap();
        assert!(!stage.join(OWNER_FILE).exists());
        assert!(!managed_executable_present(&stage, platform));
        fs::write(
            stage.join(OWNER_FILE),
            serde_json::to_vec(&ownership).unwrap(),
        )
        .unwrap();
        assert!(managed_executable_present(&stage, platform));
        fs::remove_file(stage.join(platform.executable())).unwrap();
        assert!(!managed_executable_present(&stage, platform));
        assert!(check_owned_destination(&stage, platform).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_with_unexpected_executable_path_is_rejected() {
        let root = fixture();
        let archive = distribution(&root, Platform::LinuxX64, &["another/antigravity"]);
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        assert!(stage_executable(&archive, &stage, Platform::LinuxX64).is_err());
        assert_eq!(fs::read_dir(&stage).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn archive_with_an_extra_entry_is_not_accepted() {
        let root = fixture();
        let archive = distribution(&root, Platform::LinuxX64, &["antigravity", "another"]);
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        assert!(stage_executable(&archive, &stage, Platform::LinuxX64).is_err());
        assert!(!stage.join(OWNER_FILE).exists());
        assert!(!stage.join("another").exists());
        fs::remove_dir_all(root).unwrap();
    }

    fn owned_installation(root: &Path) -> PathBuf {
        let archive = distribution(root, Platform::WindowsX64, &[]);
        let directory = platform_directory(root, Platform::WindowsX64);
        fs::create_dir_all(&directory).unwrap();
        let ownership = stage_executable(&archive, &directory, Platform::WindowsX64).unwrap();
        fs::write(
            directory.join(OWNER_FILE),
            serde_json::to_vec(&ownership).unwrap(),
        )
        .unwrap();
        directory
    }

    #[test]
    fn signature_verifier_clears_foreign_powershell_module_search_path() {
        let command = signature_verification_command(
            "powershell.exe",
            Path::new(r"C:\synthetic ACP directory"),
            Platform::WindowsX64,
        )
        .unwrap();
        let module_path = command
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("PSModulePath"));
        assert!(matches!(module_path, Some((_, None))));
    }

    #[tokio::test]
    async fn signature_verifier_still_rejects_unsigned_binaries() {
        let root = fixture();
        let directory = owned_installation(&root);
        let error = verify_windows_signatures(&directory, Platform::WindowsX64)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("does not have a valid Google LLC signature"),
            "publisher verification did not reach the real signature rejection: {error:#}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn concurrent_repeated_install_preserves_owned_executable_without_download() {
        let root = fixture();
        let directory = owned_installation(&root);
        let original = fs::read(directory.join(OWNER_FILE)).unwrap();
        let (first, second) = tokio::join!(
            install_distribution(&root, Platform::WindowsX64),
            install_distribution(&root, Platform::WindowsX64),
        );
        assert_eq!(first.unwrap(), directory);
        assert_eq!(second.unwrap(), directory);
        assert_eq!(fs::read(directory.join(OWNER_FILE)).unwrap(), original);
        assert_eq!(
            fs::read_dir(directory.parent().unwrap()).unwrap().count(),
            1
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn activation_failure_restores_previous_owned_installation() {
        let root = fixture();
        let target = owned_installation(&root);
        let original = fs::read(target.join("agy.exe")).unwrap();
        assert!(
            activate_stage(&root.join("missing-stage"), &target, Platform::WindowsX64).is_err()
        );
        assert!(managed_executable_present(&target, Platform::WindowsX64));
        assert_eq!(fs::read(target.join("agy.exe")).unwrap(), original);
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn authoritative_custom_and_other_provider_ids_do_not_prepare_antigravity() {
        let unselected = crate::agent_source::AgentSource::Wsl {
            distro: "not a valid selected distro!".into(),
        };
        for id in [
            "custom:antigravity",
            "custom",
            "copilot",
            "unknown-provider",
        ] {
            prepare(
                "antigravity acp --process-per-session",
                Some(id),
                &unselected,
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn explicit_antigravity_commands_preserve_existing_installation_ownership() {
        let unselected = crate::agent_source::AgentSource::Wsl {
            distro: "not a valid selected distro!".into(),
        };
        for command in [
            r"C:\Tools\agy_acp_server.exe",
            r#""C:\Tools With Spaces\agy_acp_server.exe""#,
            "/home/user/agents/antigravity acp --process-per-session",
            "./agents/antigravity acp --process-per-session",
            "agent-wrapper --stdio",
        ] {
            prepare(command, Some("antigravity"), &unselected)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn bare_antigravity_preparation_still_validates_the_selected_source() {
        let unselected = crate::agent_source::AgentSource::Wsl {
            distro: "not a valid selected distro!".into(),
        };
        let error = prepare(
            "antigravity acp --process-per-session",
            Some("antigravity"),
            &unselected,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("WSL source is invalid"));
    }

    #[test]
    fn owned_partial_install_does_not_adopt_additional_user_files() {
        let root = fixture();
        let archive = distribution(&root, Platform::WindowsX64, &[]);
        let stage = root.join("stage");
        fs::create_dir(&stage).unwrap();
        let ownership = stage_executable(&archive, &stage, Platform::WindowsX64).unwrap();
        fs::write(
            stage.join(OWNER_FILE),
            serde_json::to_vec(&ownership).unwrap(),
        )
        .unwrap();
        fs::write(stage.join("user-settings.txt"), b"preserve").unwrap();
        assert!(check_owned_destination(&stage, Platform::WindowsX64).is_err());
        assert_eq!(
            fs::read(stage.join("user-settings.txt")).unwrap(),
            b"preserve"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wsl_target_rejects_windows_mounts_and_unsupported_architectures() {
        assert!(parse_wsl_install_target(
            r"__WTA_ACP_TARGET__
linux-x86_64
/mnt/c/agent
owner
__WTA_ACP_TARGET_END__"
        )
        .is_err());
        assert!(parse_wsl_install_target(
            r"__WTA_ACP_TARGET__
unsupported
/home/user/agent
owner
__WTA_ACP_TARGET_END__"
        )
        .is_err());
        let (_, path, _) = parse_wsl_install_target(
            r"__WTA_ACP_TARGET__
linux-x86_64
/home/user/agent path
owner
__WTA_ACP_TARGET_END__",
        )
        .unwrap();
        assert_eq!(path, "/home/user/agent path");
    }

    #[test]
    fn distributions_pin_both_source_and_architecture() {
        for platform in [
            Platform::WindowsX64,
            Platform::WindowsArm64,
            Platform::LinuxX64,
            Platform::LinuxArm64,
        ] {
            assert_eq!(platform.archive_sha256().len(), 64);
            assert!(platform
                .archive_url()
                .starts_with("https://storage.googleapis.com/antigravity-public/antigravity-cli/"));
            assert!(platform.archive_url().contains(FALLBACK_VERSION));
        }
        assert_ne!(
            Platform::WindowsX64.archive_sha256(),
            Platform::WindowsArm64.archive_sha256()
        );
        assert_ne!(
            Platform::WindowsX64.executable(),
            Platform::LinuxX64.executable()
        );
    }

    #[test]
    fn unowned_destination_is_not_replaced() {
        let root = std::env::temp_dir().join(format!("wta-acp-owner-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let file = root.join("agy.exe");
        fs::write(&file, b"user-owned").unwrap();
        assert!(check_owned_destination(&root, Platform::WindowsX64).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"user-owned");
        fs::remove_file(file).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
