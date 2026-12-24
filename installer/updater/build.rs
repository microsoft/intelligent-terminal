// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    for path in ["build.rs", "updater.rc", "updater.manifest"] {
        println!("cargo:rerun-if-changed={path}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR")).join("updater.res");
    let kits = PathBuf::from(env::var_os("ProgramFiles(x86)").expect("Windows SDK prerequisite"))
        .join("Windows Kits\\10\\bin");
    let mut versions = fs::read_dir(&kits)
        .expect("Windows SDK bin prerequisite")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect::<Vec<_>>();
    versions.sort();
    versions.reverse();
    let compiler = versions
        .into_iter()
        .map(|p| p.join("x64\\rc.exe"))
        .find(|p| p.is_file())
        .expect("Windows SDK rc.exe prerequisite");
    let status = Command::new(compiler)
        .arg("/nologo")
        .arg("/fo")
        .arg(&output)
        .arg("updater.rc")
        .status()
        .expect("launch resource compiler");
    assert!(status.success(), "resource compilation failed");
    println!(
        "cargo:rustc-link-arg-bin=TerminalUpdater={}",
        output.display()
    );
    // A 32-bit test executable containing "update" in its filename must not
    // trigger Windows' legacy installer-elevation heuristic.
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
            .join("updater.manifest")
            .display()
    );
}
