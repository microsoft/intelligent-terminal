// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Component, Path, PathBuf},
};

use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    Storage::Packaging::Appx::{
        FindPackagesByPackageFamily, GetPackagePathByFullName, PACKAGE_FILTER_HEAD,
        PACKAGE_PROPERTY_DEVELOPMENT_MODE,
    },
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_NO_PACKAGE_REDIRECTION},
};

use super::{paths_equivalent, CliKind, MARKETPLACE_NAME, PLUGIN_NAME, STAGING_SUBDIR};

const FAMILY: &str = "Microsoft.IntelligentTerminal_8wekyb3d8bbwe";
const DEV_FAMILY: &str = "IntelligentTerminal_rd9vj3e6a2mbr";
const BUNDLE: &str = r"wt-agent-hooks\copilot";

#[derive(PartialEq, Eq)]
pub(super) struct CopilotPackage {
    root: PathBuf,
    version: [u16; 4],
}

impl CopilotPackage {
    pub(super) fn contains_worker(&self, image: &Path) -> bool {
        paths_equivalent(image, &self.root.join("wta.exe"))
    }

    pub(super) fn registered() -> Option<Self> {
        let family: Vec<u16> = FAMILY.encode_utf16().chain(Some(0)).collect();
        let mut count = 1;
        let mut full_name = std::ptr::null_mut();
        let mut names = [0; 256];
        let mut length = names.len() as u32;
        let mut properties = 0;
        // SAFETY: Each output points to storage sized by the supplied counts.
        let status = unsafe {
            FindPackagesByPackageFamily(
                family.as_ptr(),
                PACKAGE_FILTER_HEAD,
                &mut count,
                &mut full_name,
                &mut length,
                names.as_mut_ptr(),
                &mut properties,
            )
        };
        if status != ERROR_SUCCESS
            || count != 1
            || full_name != names.as_mut_ptr()
            || properties & PACKAGE_PROPERTY_DEVELOPMENT_MODE != 0
        {
            return None;
        }
        let version = package_version(&utf16_path_text(&names, length)?.into_string().ok()?)?;
        let mut path = vec![0; 32768];
        let mut path_length = path.len() as u32;
        // SAFETY: The package name just returned by Windows is NUL terminated.
        if unsafe { GetPackagePathByFullName(full_name, &mut path_length, path.as_mut_ptr()) }
            != ERROR_SUCCESS
        {
            return None;
        }
        let root = PathBuf::from(utf16_path_text(&path, path_length)?);
        if !root.is_absolute()
            || root.file_name()? != utf16_path_text(&names, length)?.as_os_str()
            || !root
                .parent()?
                .file_name()?
                .to_str()?
                .eq_ignore_ascii_case("WindowsApps")
        {
            return None;
        }
        Some(Self { root, version })
    }

    pub(super) fn catalog(&self) -> Option<PathBuf> {
        let bundle = self.root.join(BUNDLE);
        let manifest = read_value(&bundle.join(r".github\plugin\marketplace.json"))?;
        let plugins = manifest["plugins"].as_array()?;
        let plugin = read_value(&bundle.join(r"wt-agent-hooks\plugin.json"))?;
        let hooks = read_value(&bundle.join(r"wt-agent-hooks\hooks\hooks.json"))?;
        if manifest["name"].as_str() != Some(MARKETPLACE_NAME)
            || !plugins.iter().any(|entry| {
                entry["name"].as_str() == Some(PLUGIN_NAME)
                    && entry["source"].as_str() == Some("./wt-agent-hooks")
            })
            || plugin["name"].as_str() != Some(PLUGIN_NAME)
            || !hooks["hooks"]
                .as_object()
                .is_some_and(|hooks| !hooks.is_empty())
        {
            return None;
        }
        Some(bundle)
    }

    pub(super) fn owns_recoverable_catalog(&self, cli: CliKind, path: &Path) -> bool {
        self.owns_older_provider_catalog(cli, path) || self.owns_removed_dev_catalog(cli, path)
    }

    fn owns_removed_dev_catalog(&self, cli: CliKind, path: &Path) -> bool {
        // In particular, do not infer absence from an empty InstallLocation:
        // a normal Dev registered from a loose VS layout can have no path.
        self.can_reclaim_dev_source(
            cli,
            path,
            local_app_data,
            Path::try_exists,
            dev_registration_is_absent,
        )
    }

    fn can_reclaim_dev_source(
        &self,
        cli: CliKind,
        path: &Path,
        local: impl FnOnce() -> Option<PathBuf>,
        exists: impl FnOnce(&Path) -> std::io::Result<bool>,
        dev_absent: impl FnOnce() -> bool,
    ) -> bool {
        let owned = if self.is_packaged_dev_source(cli, path) {
            // A residual or staged install in this location is not proof of
            // removal. Test the package root, not just its catalog.
            path.parent()
                .and_then(Path::parent)
                .is_some_and(|root| matches!(exists(root), Ok(false)))
        } else {
            local().is_some_and(|local| is_dev_cache_source(cli, path, &local))
        };
        owned && dev_absent()
    }

    fn is_packaged_dev_source(&self, cli: CliKind, path: &Path) -> bool {
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return false;
        }
        let Some(old_root) = path.parent().and_then(Path::parent) else {
            return false;
        };
        old_root
            .parent()
            .zip(self.root.parent())
            .is_some_and(|(old, current)| paths_equivalent(old, current))
            && paths_equivalent(path, &old_root.join("wt-agent-hooks").join(cli.dir_name()))
            && old_root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    package_version_for(name, "IntelligentTerminal", "rd9vj3e6a2mbr").is_some()
                })
    }

    pub(super) fn owns_older_provider_catalog(&self, cli: CliKind, path: &Path) -> bool {
        let Some(old_root) = path.parent().and_then(Path::parent) else {
            return false;
        };
        // A look-alike "WindowsApps" directory elsewhere is not ownership.
        // If the package moved to a different volume, leave the old entry
        // untouched unless there is independent proof of the old location.
        old_root
            .parent()
            .zip(self.root.parent())
            .is_some_and(|(old, current)| paths_equivalent(old, current))
            && paths_equivalent(path, &old_root.join("wt-agent-hooks").join(cli.dir_name()))
            && old_root
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(package_version)
                .is_some_and(|version| version < self.version)
    }

    pub(super) fn catalog_for(&self, cli: CliKind) -> Option<PathBuf> {
        let bundle = self.root.join("wt-agent-hooks").join(cli.dir_name());
        let (market, plugin_meta, source_key) = match cli {
            CliKind::Claude => (
                r".claude-plugin\marketplace.json",
                r".claude-plugin\plugin.json",
                "source",
            ),
            CliKind::Codex => (
                r".agents\plugins\marketplace.json",
                r".codex-plugin\plugin.json",
                "path",
            ),
            _ => return None,
        };
        let manifest = read_value(&bundle.join(market))?;
        let plugin = bundle.join(PLUGIN_NAME);
        let metadata = read_value(&plugin.join(plugin_meta))?;
        let hooks = read_value(&plugin.join(r"hooks\hooks.json"))?;
        let listed = manifest["plugins"].as_array()?.iter().any(|entry| {
            let source = if source_key == "source" {
                &entry["source"]
            } else {
                &entry["source"]["path"]
            };
            entry["name"].as_str() == Some(PLUGIN_NAME)
                && source.as_str() == Some("./wt-agent-hooks")
        });
        (listed
            && manifest["name"].as_str() == Some(MARKETPLACE_NAME)
            && metadata["name"].as_str() == Some(PLUGIN_NAME)
            && hooks["hooks"]
                .as_object()
                .is_some_and(|hooks| !hooks.is_empty()))
        .then_some(bundle)
    }
}

pub(super) fn read_bounded(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::{self, Read};
    const LIMIT: u64 = 4 * 1024 * 1024;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("hook configuration exceeds read limit"));
    }
    Ok(Some(bytes))
}

pub(super) fn read_value(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&read_bounded(path).ok()??).ok()
}

pub(super) fn read_copilot_settings(path: &Path) -> std::io::Result<Option<serde_json::Value>> {
    read_bounded(path)?
        .map(|bytes| {
            let text = std::str::from_utf8(&bytes).map_err(std::io::Error::other)?;
            serde_json::from_str(&super::strip_jsonc_line_comments(text)).map_err(Into::into)
        })
        .transpose()
}

fn utf16_path_text(buffer: &[u16], length: u32) -> Option<OsString> {
    let text = buffer.get(..length as usize)?.strip_suffix(&[0])?;
    (!text.is_empty() && !text.contains(&0)).then(|| OsString::from_wide(text))
}

fn package_version(full_name: &str) -> Option<[u16; 4]> {
    package_version_for(full_name, "Microsoft.IntelligentTerminal", "8wekyb3d8bbwe")
}

fn package_version_for(
    full_name: &str,
    expected_identity: &str,
    expected_publisher: &str,
) -> Option<[u16; 4]> {
    let mut parts = full_name.split('_');
    let identity = parts.next()?;
    let version = parts.next()?;
    let arch = parts.next()?;
    let resource = parts.next()?;
    let publisher = parts.next()?;
    if !identity.eq_ignore_ascii_case(expected_identity)
        || !publisher.eq_ignore_ascii_case(expected_publisher)
        || !matches!(arch, "x64" | "arm64" | "x86")
        || !resource.is_empty()
        || parts.next().is_some()
    {
        return None;
    }
    let mut result = [0; 4];
    let mut components = version.split('.');
    for dst in &mut result {
        *dst = components.next()?.parse().ok()?;
    }
    components.next().is_none().then_some(result)
}

fn dev_registration_is_absent() -> bool {
    let family: Vec<u16> = DEV_FAMILY.encode_utf16().chain(Some(0)).collect();
    let mut count = 0;
    let mut length = 0;
    // SAFETY: null output buffers and zero capacities request the required sizes.
    let status = unsafe {
        FindPackagesByPackageFamily(
            family.as_ptr(),
            PACKAGE_FILTER_HEAD,
            &mut count,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    no_dev_registration(status, count)
}

fn no_dev_registration(status: u32, count: u32) -> bool {
    status == ERROR_SUCCESS && count == 0
}

pub(super) fn local_app_data() -> Option<PathBuf> {
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(memory: *mut std::ffi::c_void);
    }
    let mut path = std::ptr::null_mut();
    // SAFETY: the shell supplies a NUL-terminated task-allocated string.
    // Bypass package-specific redirection, not file permissions, so normal
    // Dev and the official package coordinate through the same user root.
    let status = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_LocalAppData,
            KF_FLAG_NO_PACKAGE_REDIRECTION as u32,
            std::ptr::null_mut(),
            &mut path,
        )
    };
    if path.is_null() {
        return None;
    }
    let resolved = if status >= 0 {
        let len = (0..32768).find(|&index| unsafe { *path.add(index) == 0 });
        len.map(|len| {
            PathBuf::from(OsString::from_wide(unsafe {
                std::slice::from_raw_parts(path, len)
            }))
        })
        .filter(|path| path.is_absolute())
    } else {
        None
    };
    unsafe {
        CoTaskMemFree(path.cast());
    }
    resolved
}

fn is_dev_cache_source(cli: CliKind, source: &Path, local: &Path) -> bool {
    if !source.is_absolute()
        || source
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return false;
    }
    let root = local.join("Packages").join(DEV_FAMILY);
    let cache = root.join(r"LocalCache\Local\IntelligentTerminal");
    let state = root.join(r"LocalState\IntelligentTerminal");
    match cli {
        CliKind::Claude | CliKind::Codex => [cache, state]
            .iter()
            .any(|root| paths_equivalent(source, &root.join(STAGING_SUBDIR).join(cli.dir_name()))),
        CliKind::Copilot => {
            paths_equivalent(
                source,
                &cache.join("copilot-plugin-src").join(MARKETPLACE_NAME),
            ) || paths_equivalent(
                source,
                &cache.join("hook-bundle-fallback").join(cli.dir_name()),
            )
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_hooks_installer::copilot_repoint::{plan_repoint, Repoint};

    #[test]
    #[ignore = "read-only check requiring a registered production Terminal package"]
    fn resolves_the_registered_production_catalog() {
        let package = CopilotPackage::registered().expect("registered production package");
        assert!(
            package.catalog().is_some(),
            "protected package catalog must load"
        );
    }

    #[test]
    fn owns_only_older_catalog_in_registered_package_store() {
        let package = CopilotPackage {
            root: r"Q:\WindowsApps\Microsoft.IntelligentTerminal_2.0.0.0_x64__8wekyb3d8bbwe".into(),
            version: [2, 0, 0, 0],
        };
        assert!(package.contains_worker(&package.root.join("wta.exe")));
        assert!(!package.contains_worker(Path::new(r"Q:\dev\wta.exe")));
        for (root, expected) in [
            (
                r"Q:\WindowsApps\Microsoft.IntelligentTerminal_1.0.0.0_x64__8wekyb3d8bbwe",
                true,
            ),
            (
                r"Q:\WindowsApps\Microsoft.IntelligentTerminal_3.0.0.0_x64__8wekyb3d8bbwe",
                false,
            ),
            (
                r"Q:\WindowsApps\Microsoft.IntelligentTerminal_1.0.0.0_x64__unrelated",
                false,
            ),
            (
                r"Q:\staging\WindowsApps\Microsoft.IntelligentTerminal_1.0.0.0_x64__8wekyb3d8bbwe",
                false,
            ),
        ] {
            assert_eq!(
                package
                    .owns_older_provider_catalog(CliKind::Copilot, &Path::new(root).join(BUNDLE)),
                expected
            );
        }
    }

    #[test]
    fn absent_standard_dev_can_be_reclaimed_but_installed_or_ambiguous_dev_cannot() {
        let package = CopilotPackage {
            root: r"Q:\WindowsApps\Microsoft.IntelligentTerminal_2.0.0.0_x64__8wekyb3d8bbwe".into(),
            version: [2, 0, 0, 0],
        };
        let local = || Some(PathBuf::from(r"C:\Users\fixture\AppData\Local"));
        let dev = Path::new(r"Q:\WindowsApps\IntelligentTerminal_8.0.0.0_x64__rd9vj3e6a2mbr");
        for cli in [CliKind::Copilot, CliKind::Claude, CliKind::Codex] {
            let source = dev.join("wt-agent-hooks").join(cli.dir_name());
            assert!(package.can_reclaim_dev_source(
                cli,
                &source,
                local,
                |root| {
                    assert_eq!(root, dev);
                    Ok(false)
                },
                || true
            ));
            assert!(!package.can_reclaim_dev_source(cli, &source, local, |_| Ok(false), || false));
            assert!(!package.can_reclaim_dev_source(cli, &source, local, |_| Ok(true), || true));
            assert!(!package.can_reclaim_dev_source(
                cli,
                &source,
                local,
                |_| { Err(std::io::ErrorKind::PermissionDenied.into()) },
                || true
            ));
        }
        assert!(no_dev_registration(ERROR_SUCCESS, 0));
        assert!(!no_dev_registration(ERROR_SUCCESS, 1));
        assert!(!no_dev_registration(122, 1));
        assert!(!no_dev_registration(5, 0));
    }

    #[test]
    fn only_exact_dev_cache_or_same_volume_package_qualifies_not_loose_custom_or_current() {
        let package = CopilotPackage {
            root: r"Q:\WindowsApps\Microsoft.IntelligentTerminal_2.0.0.0_x64__8wekyb3d8bbwe".into(),
            version: [2, 0, 0, 0],
        };
        let local = || Some(PathBuf::from(r"C:\Users\fixture\AppData\Local"));
        for (cli, cache) in [
            (
                CliKind::Claude,
                r"LocalCache\Local\IntelligentTerminal\hook-bundle-staging\claude",
            ),
            (
                CliKind::Codex,
                r"LocalState\IntelligentTerminal\hook-bundle-staging\codex",
            ),
            (
                CliKind::Copilot,
                r"LocalCache\Local\IntelligentTerminal\copilot-plugin-src\wt-local",
            ),
        ] {
            let path = local()
                .unwrap()
                .join("Packages")
                .join(DEV_FAMILY)
                .join(cache);
            assert!(package.can_reclaim_dev_source(
                cli,
                &path,
                local,
                |_| panic!("not a package root"),
                || true
            ));
            assert!(!package.can_reclaim_dev_source(
                cli,
                &path,
                local,
                |_| panic!("not a package root"),
                || false
            ));
            assert!(!package.can_reclaim_dev_source(
                cli,
                &path.join("custom"),
                local,
                |_| Ok(false),
                || true
            ));
        }
        for path in [
            r"R:\WindowsApps\IntelligentTerminal_8.0.0.0_x64__rd9vj3e6a2mbr\wt-agent-hooks\copilot",
            r"Q:\WindowsApps\IntelligentTerminal.Worktree.Sample_8.0.0.0_x64__rd9vj3e6a2mbr\wt-agent-hooks\copilot",
            r"Q:\worktrees\custom\bin\x64\Debug\AppX\wt-agent-hooks\copilot",
            r"Q:\WindowsApps\Microsoft.IntelligentTerminal_2.0.0.0_x64__8wekyb3d8bbwe\wt-agent-hooks\copilot",
        ] {
            assert!(
                !package.can_reclaim_dev_source(
                    CliKind::Copilot,
                    Path::new(path),
                    local,
                    |_| Ok(false),
                    || true
                ),
                "{path}"
            );
        }
    }

    #[test]
    fn dev_recovery_prepares_only_the_catalog_path_and_is_inert_after_repair() {
        let package = CopilotPackage {
            root: r"Q:\WindowsApps\Microsoft.IntelligentTerminal_2.0.0.0_x64__8wekyb3d8bbwe".into(),
            version: [2, 0, 0, 0],
        };
        let prior = Path::new(r"Q:\WindowsApps\IntelligentTerminal_8.0.0.0_x64__rd9vj3e6a2mbr")
            .join(BUNDLE);
        let current = package.root.join(BUNDLE);
        let mut settings = serde_json::json!({
            "enabledPlugins": {"wt-agent-hooks@wt-local": false},
            "extraKnownMarketplaces": {
                "wt-local": {"source": {"source": "directory", "path": prior}, "label": "retain"},
                "custom": {"source":{"source":"directory","path":r"Q:\custom"}}
            }
        });
        let map = settings["extraKnownMarketplaces"].as_object().unwrap();
        let decide = |absent| {
            plan_repoint(map, map, &current, |source| {
                package.can_reclaim_dev_source(
                    CliKind::Copilot,
                    source,
                    || None,
                    |_| Ok(false),
                    || absent,
                )
            })
        };
        assert_eq!(decide(false), Repoint::Unchanged);
        let Repoint::Replace { expected, updated } = decide(true) else {
            panic!("owned unregistered Dev should be repaired");
        };
        assert_eq!(expected, settings["extraKnownMarketplaces"]["wt-local"]);
        assert_eq!(updated["label"], "retain");
        assert_eq!(updated["source"]["path"], current.to_str().unwrap());
        settings["extraKnownMarketplaces"]["wt-local"] = updated;
        assert_eq!(settings["enabledPlugins"]["wt-agent-hooks@wt-local"], false);
        assert_eq!(
            settings["extraKnownMarketplaces"]["custom"]["source"]["path"],
            r"Q:\custom"
        );
        let map = settings["extraKnownMarketplaces"].as_object().unwrap();
        assert_eq!(
            plan_repoint(map, map, &current, |_| panic!("already current")),
            Repoint::Unchanged
        );
    }
}
