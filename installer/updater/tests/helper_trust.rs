// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use terminal_update::helper_trust::{authorize, Signature};
use terminal_update::windows_adapter::{signature_status, verify_helper, LockedArtifact};

fn artifact_directory() -> std::path::PathBuf {
    let directory = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../Generated Files/self-update");
    std::fs::create_dir_all(&directory).unwrap();
    directory.canonicalize().unwrap()
}

#[test]
fn signed_caller_requires_valid_identical_signer() {
    let caller = Signature::Valid([1; 32]);
    assert!(authorize(caller, Signature::Valid([1; 32])).is_ok());
    assert!(authorize(caller, Signature::Valid([2; 32])).is_err());
    assert!(authorize(caller, Signature::Unsigned).is_err());
    assert!(authorize(caller, Signature::Invalid).is_err());
}

#[test]
fn unsigned_caller_accepts_own_unsigned_or_valid_helper_not_invalid() {
    assert!(authorize(Signature::Unsigned, Signature::Unsigned).is_ok());
    assert!(authorize(Signature::Unsigned, Signature::Valid([1; 32])).is_ok());
    assert!(authorize(Signature::Unsigned, Signature::Invalid).is_err());
}

#[test]
fn invalid_caller_never_becomes_unsigned() {
    for helper in [
        Signature::Unsigned,
        Signature::Valid([1; 32]),
        Signature::Invalid,
    ] {
        assert!(authorize(Signature::Invalid, helper).is_err());
    }
}

#[test]
fn actual_unsigned_test_caller_accepts_bundled_unsigned_helper() {
    let caller = LockedArtifact::open(&std::env::current_exe().unwrap()).unwrap();
    let signature = signature_status(&caller).unwrap();
    assert_eq!(signature, Signature::Unsigned);
    let helper =
        LockedArtifact::open(std::path::Path::new(env!("CARGO_BIN_EXE_TerminalUpdater"))).unwrap();
    verify_helper(&helper, signature).unwrap();
    assert!(verify_helper(&helper, Signature::Valid([1; 32])).is_err());
}

#[test]
fn actual_signed_matching_mismatched_and_tampered_images() {
    let sdk = std::path::PathBuf::from(std::env::var_os("ProgramFiles(x86)").unwrap())
        .join("Windows Kits/10/bin");
    let mut versions: Vec<_> = std::fs::read_dir(sdk)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    versions.sort();
    let source = versions
        .into_iter()
        .rev()
        .map(|p| p.join("x64/signtool.exe"))
        .find(|p| p.is_file())
        .unwrap();
    let signed = LockedArtifact::open(&source).unwrap();
    let signature = signature_status(&signed).unwrap();
    assert!(matches!(signature, Signature::Valid(_)));
    assert!(authorize(signature, signature).is_ok());
    assert!(authorize(signature, Signature::Unsigned).is_err());
    let other_path = std::env::var_os("ITU_WRONG_SIGNER")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(
                std::env::var_os("ProgramW6432")
                    .or_else(|| std::env::var_os("ProgramFiles"))
                    .unwrap(),
            )
            .join("Git\\cmd\\git.exe")
        });
    let other = signature_status(&LockedArtifact::open(&other_path).unwrap()).unwrap();
    assert!(matches!(other, Signature::Valid(_)));
    assert_ne!(signature, other);
    assert!(authorize(signature, other).is_err());
    let copy = artifact_directory().join(format!("signature-negative-{}.exe", std::process::id()));
    std::fs::copy(source, &copy).unwrap();
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
        file.seek(SeekFrom::Start(1024)).unwrap();
        file.write_all(b"tampered").unwrap();
    }
    assert!(signature_status(&LockedArtifact::open(&copy).unwrap()).is_err());
    std::fs::write(&copy, b"MZ unsigned but not a valid executable").unwrap();
    assert!(signature_status(&LockedArtifact::open(&copy).unwrap()).is_err());
    std::fs::remove_file(copy).unwrap();
}

#[test]
fn malformed_certificate_directory_is_not_unsigned() {
    let copy = artifact_directory().join(format!("malformed-signature-{}.exe", std::process::id()));
    let mut bytes = std::fs::read(env!("CARGO_BIN_EXE_TerminalUpdater")).unwrap();
    let pe = u32::from_le_bytes(bytes[60..64].try_into().unwrap()) as usize;
    let optional = pe + 24;
    let directory = optional
        + match u16::from_le_bytes([bytes[optional], bytes[optional + 1]]) {
            0x10b => 96,
            0x20b => 112,
            _ => panic!("expected PE"),
        }
        + 32;
    bytes[directory..directory + 4].copy_from_slice(&0xfffffff0u32.to_le_bytes());
    bytes[directory + 4..directory + 8].copy_from_slice(&64u32.to_le_bytes());
    std::fs::write(&copy, bytes).unwrap();
    assert!(signature_status(&LockedArtifact::open(&copy).unwrap()).is_err());
    std::fs::remove_file(copy).unwrap();
}

#[test]
#[ignore = "requires ignored-artifact untrusted signed PE fixture; no certificate imports"]
fn actual_untrusted_signature_is_never_unsigned() {
    let path = std::path::PathBuf::from(std::env::var_os("ITU_UNTRUSTED_IMAGE").unwrap());
    let artifact = LockedArtifact::open(&path).unwrap();
    let error = signature_status(&artifact).unwrap_err();
    assert!(error.contains("local Authenticode trust failed"), "{error}");
    println!("Actual untrusted signature rejected: {error}");
    assert!(verify_helper(&artifact, Signature::Unsigned).is_err());
}
