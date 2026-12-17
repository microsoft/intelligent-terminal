// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::PathBuf};
use windows::{
    core::{PCSTR, PCWSTR},
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{
            GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        },
    },
};

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: exactly one owner frees this successful LoadLibraryEx result.
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

#[test]
#[ignore = "build the matching-architecture cdylib and set ITU_TEST_LIBRARY; never deploys"]
fn u9_real_dll_exports_system_abi_and_owned_context_on_both_architectures() {
    let path = PathBuf::from(std::env::var_os("ITU_TEST_LIBRARY").expect("set ITU_TEST_LIBRARY"));
    assert!(path.is_absolute());
    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: the absolute caller-selected test DLL path is terminated and
    // retained; each bound signature is exactly the public ABI header type.
    unsafe {
        let library = Library(
            LoadLibraryExW(
                PCWSTR(path.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .unwrap(),
        );
        macro_rules! bind {
            ($name:literal,$kind:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $kind>(
                    GetProcAddress(library.0, PCSTR(concat!($name, "\0").as_ptr())).expect($name),
                )
            };
        }
        let abi = bind!("itu_abi_version", unsafe extern "system" fn() -> u32);
        let create = bind!(
            "itu_create",
            unsafe extern "system" fn(u32, *mut *mut c_void) -> i32
        );
        let version = bind!(
            "itu_version",
            unsafe extern "system" fn(*mut c_void, *mut u8, usize, *mut usize) -> i32
        );
        let check = bind!("itu_check", unsafe extern "system" fn(*mut c_void) -> i32);
        let prepare = bind!("itu_prepare", unsafe extern "system" fn(*mut c_void) -> i32);
        let start = bind!("itu_start", unsafe extern "system" fn(*mut c_void) -> i32);
        let commit = bind!("itu_commit", unsafe extern "system" fn(*mut c_void) -> i32);
        let cancel = bind!("itu_cancel", unsafe extern "system" fn(*mut c_void) -> i32);
        let destroy = bind!("itu_destroy", unsafe extern "system" fn(*mut c_void));
        // Verify the exact entry points used by the hosted client without
        // invoking any installed package's automatic stage or startup flow.
        let _refresh_automatic = bind!("itu_refresh_automatic", unsafe extern "system" fn() -> i32);
        let _start_automatic = bind!("itu_start_automatic", unsafe extern "system" fn(i32) -> i32);
        assert_eq!(abi(), 1);
        assert_eq!(check(std::ptr::null_mut()), -1);
        let mut context = std::ptr::dangling_mut();
        assert_eq!(create(2, &mut context), -1);
        assert!(context.is_null());
        assert_eq!(create(1, &mut context), 0);
        assert!(!context.is_null());
        let mut bytes = [0xabu8; 16];
        let mut required = usize::MAX;
        assert_eq!(
            version(context, bytes.as_mut_ptr(), bytes.len(), &mut required),
            1
        );
        assert_eq!(required, 0);
        assert_eq!(bytes, [0xab; 16]);
        assert_eq!(cancel(context), 0);
        assert_eq!(cancel(context), 0);
        assert_eq!(prepare(context), -2);
        assert_eq!(start(context), -2);
        assert_eq!(commit(context), -2);
        destroy(context);
        destroy(std::ptr::null_mut());
    }
}
