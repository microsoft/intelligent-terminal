// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    Storage::Packaging::Appx::{
        FindPackagesByPackageFamily, GetPackagePathByFullName, PACKAGE_FILTER_HEAD,
        PACKAGE_PROPERTY_DEVELOPMENT_MODE,
    },
};

use super::{paths_equivalent, CliKind, MARKETPLACE_NAME, PLUGIN_NAME};

const FAMILY: &str = "Microsoft.IntelligentTerminal_8wekyb3d8bbwe";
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

    pub(super) fn owns_older_catalog(&self, path: &Path) -> bool {
        self.owns_older_provider_catalog(CliKind::Copilot, path)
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

pub(super) fn read_value(path: &Path) -> Option<serde_json::Value> {
    use std::io::Read;
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn utf16_path_text(buffer: &[u16], length: u32) -> Option<OsString> {
    let text = buffer.get(..length as usize)?.strip_suffix(&[0])?;
    (!text.is_empty() && !text.contains(&0)).then(|| OsString::from_wide(text))
}

fn package_version(full_name: &str) -> Option<[u16; 4]> {
    let mut parts = full_name.split('_');
    let identity = parts.next()?;
    let version = parts.next()?;
    let arch = parts.next()?;
    let resource = parts.next()?;
    let publisher = parts.next()?;
    if !identity.eq_ignore_ascii_case("Microsoft.IntelligentTerminal")
        || !publisher.eq_ignore_ascii_case("8wekyb3d8bbwe")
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

#[cfg(test)]
mod tests {
    use super::*;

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
                package.owns_older_catalog(&Path::new(root).join(BUNDLE)),
                expected
            );
        }
    }
}
