// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use terminal_update::{package, policy::Version, windows_adapter::LockedArtifact};
use windows::Win32::System::SystemInformation::*;

fn sdk_tool(name: &str) -> PathBuf {
    let bin =
        PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap()).join("Windows Kits\\10\\bin");
    let mut versions = fs::read_dir(bin)
        .unwrap()
        .filter_map(|p| p.ok().map(|p| p.path()))
        .collect::<Vec<_>>();
    versions.sort();
    versions.reverse();
    versions
        .into_iter()
        .map(|p| p.join("x64").join(name))
        .find(|p| p.is_file())
        .expect("Windows SDK prerequisite")
}
fn run(tool: &Path, args: &[&std::ffi::OsStr]) {
    let output = Command::new(tool).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
fn fixture(root: &Path, architecture: &str, minimum: &str) -> PathBuf {
    let payload = root.join("payload");
    let packages = root.join("packages");
    fs::create_dir_all(&payload).unwrap();
    fs::create_dir_all(&packages).unwrap();
    let manifest = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
 xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
 xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
 IgnorableNamespaces="uap rescap">
 <Identity Name="Microsoft.IntelligentTerminal" Publisher="CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
 Version="0.3.3301.0" ProcessorArchitecture="{architecture}"/>
 <Properties><DisplayName>Isolated updater fixture</DisplayName><PublisherDisplayName>Fixture</PublisherDisplayName><Logo>logo.png</Logo></Properties>
 <Resources><Resource Language="en-US"/></Resources>
 <Dependencies><TargetDeviceFamily Name="Windows.Desktop" MinVersion="{minimum}" MaxVersionTested="{minimum}"/></Dependencies>
 <Applications><Application Id="Fixture" Executable="fixture.exe" EntryPoint="Windows.FullTrustApplication">
 <uap:VisualElements DisplayName="Fixture" Description="Not installed" Square150x150Logo="logo.png" Square44x44Logo="logo.png" BackgroundColor="transparent"/>
 </Application></Applications><Capabilities><rescap:Capability Name="runFullTrust"/></Capabilities>
</Package>"#
    );
    fs::write(payload.join("AppxManifest.xml"), manifest).unwrap();
    fs::write(
        payload.join("logo.png"),
        b"isolated fixture; never installed",
    )
    .unwrap();
    fs::write(
        payload.join("fixture.exe"),
        b"MZ isolated fixture; never executed",
    )
    .unwrap();
    let package = packages.join("fixture.msix");
    let bundle = root.join("fixture.msixbundle");
    let tool = sdk_tool("makeappx.exe");
    run(
        &tool,
        &[
            "pack".as_ref(),
            "/o".as_ref(),
            "/nv".as_ref(),
            "/d".as_ref(),
            payload.as_os_str(),
            "/p".as_ref(),
            package.as_os_str(),
        ],
    );
    run(
        &tool,
        &[
            "bundle".as_ref(),
            "/o".as_ref(),
            "/bv".as_ref(),
            "3000.3.3301.0".as_ref(),
            "/d".as_ref(),
            packages.as_os_str(),
            "/p".as_ref(),
            bundle.as_os_str(),
        ],
    );
    bundle
}

#[test]
fn u2_real_appx_reader_checks_native_architecture_and_os_before_shutdown() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Generated Files\\self-update\\engine\\fixtures")
        .join(format!("{}-bundle", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let _apartment = package::Apartment::new().unwrap();
    let mut info = SYSTEM_INFO::default();
    // SAFETY: Windows fills the owned system-information structure.
    unsafe {
        GetNativeSystemInfo(&mut info);
    }
    // SAFETY: the documented union member was initialized by GetNativeSystemInfo.
    let native = unsafe { info.Anonymous.Anonymous.wProcessorArchitecture };
    let arch = match native {
        PROCESSOR_ARCHITECTURE_AMD64 => "x64",
        PROCESSOR_ARCHITECTURE_ARM64 => "arm64",
        _ => "x86",
    };
    for (name, architecture, minimum, expected) in [
        ("supported", arch, "10.0.17763.0", true),
        ("future", arch, "99.0.0.0", false),
        (
            "other",
            if arch == "arm64" { "x64" } else { "arm64" },
            "10.0.17763.0",
            false,
        ),
    ] {
        let bundle = fixture(&root.join(name), architecture, minimum);
        let held = LockedArtifact::open(&bundle).unwrap();
        assert_eq!(
            package::verify_bundle(&held, Version([0, 3, 3301, 0])).is_ok(),
            expected,
            "{name}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}
