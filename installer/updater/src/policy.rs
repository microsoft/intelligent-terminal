// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::Result;
use serde::{Deserialize, Serialize};

pub const NAME: &str = "Microsoft.IntelligentTerminal";
pub const PUBLISHER: &str =
    "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";
pub const FAMILY: &str = "Microsoft.IntelligentTerminal_8wekyb3d8bbwe";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Version(pub [u16; 4]);

impl Version {
    pub fn parse(value: &str) -> Result<Self> {
        let value = value.strip_prefix('v').unwrap_or(value);
        let parts: Vec<_> = value.split('.').collect();
        if !(3..=4).contains(&parts.len()) {
            return Err("version must have three or four components".into());
        }
        let mut result = [0; 4];
        for (index, part) in parts.iter().enumerate() {
            if part.is_empty()
                || !part.bytes().all(|c| c.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return Err("invalid version component".into());
            }
            result[index] = part.parse().map_err(|_| "version component overflow")?;
        }
        Ok(Self(result))
    }
    pub fn full(self) -> String {
        let [a, b, c, d] = self.0;
        format!("{a}.{b}.{c}.{d}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Origin {
    Unknown,
    Unsigned,
    Inbox,
    Store,
    DeveloperUnsigned,
    DeveloperSigned,
    LineOfBusiness,
}

#[derive(Clone, Debug)]
pub struct Installation {
    pub name: String,
    pub publisher: String,
    pub family: String,
    pub version: Version,
    pub origin: Origin,
    pub development: bool,
    pub app_installer: bool,
}

pub fn eligible(install: &Installation) -> bool {
    install.name == NAME
        && install.publisher == PUBLISHER
        && install.family == FAMILY
        && !install.development
        && !install.app_installer
        && matches!(install.origin, Origin::Store | Origin::LineOfBusiness)
}

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub version: Version,
    pub tag: String,
    pub url: String,
    pub size: u64,
}

pub fn select(release: &Release, install: &Installation) -> Result<Option<Update>> {
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let version = Version::parse(&release.tag_name)?;
    if version <= install.version {
        return Ok(None);
    }
    let name = format!("{NAME}_{}_8wekyb3d8bbwe.msixbundle", version.full());
    let assets: Vec<_> = release.assets.iter().filter(|a| a.name == name).collect();
    if assets.len() != 1 {
        return Err("missing or ambiguous official bundle".into());
    }
    let asset = assets[0];
    let expected = format!(
        "https://github.com/microsoft/intelligent-terminal/releases/download/{}/{}",
        release.tag_name, name
    );
    if asset.browser_download_url != expected || asset.size == 0 || asset.size > 1024 * 1024 * 1024
    {
        return Err("unexpected release asset URL or size".into());
    }
    Ok(Some(Update {
        version,
        tag: release.tag_name.clone(),
        url: expected,
        size: asset.size,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gate {
    Wait,
    Deploy,
    Abort,
}

pub fn gate(committed: bool, exited: bool, cancelled: bool, timed_out: bool) -> Gate {
    if cancelled || timed_out || (exited && !committed) {
        Gate::Abort
    } else if committed && exited {
        Gate::Deploy
    } else {
        Gate::Wait
    }
}
