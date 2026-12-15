// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
#![allow(non_snake_case)]

// Harmless loader fixture: only the version APIs imported by the probe.
#[no_mangle]
pub extern "system" fn GetFileVersionInfoSizeW(_: *const u16, _: *mut u32) -> u32 {
    0
}
#[no_mangle]
pub extern "system" fn GetFileVersionInfoW(_: *const u16, _: u32, _: u32, _: *mut u8) -> i32 {
    0
}
#[no_mangle]
pub extern "system" fn VerQueryValueW(
    _: *const u8,
    _: *const u16,
    _: *mut *mut u8,
    _: *mut u32,
) -> i32 {
    0
}
