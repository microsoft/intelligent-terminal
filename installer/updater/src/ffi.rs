// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::{
    engine::Engine,
    package::{self, Apartment},
    process::{self, WindowsPlatform},
};
use std::{
    ffi::c_void,
    panic::{catch_unwind, AssertUnwindSafe},
};

pub const ABI_VERSION: u32 = 1;
pub const OK: i32 = 0;
pub const NO_UPDATE: i32 = 1;
pub const BUFFER_TOO_SMALL: i32 = 2;
pub const INVALID_ARGUMENT: i32 = -1;
pub const FAILED: i32 = -2;
type Context = Engine<WindowsPlatform>;

fn boundary(work: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or(FAILED)
}

unsafe fn with_context(
    ctx: *mut c_void,
    apartment: bool,
    work: impl FnOnce(&mut Context) -> crate::Result<i32>,
) -> i32 {
    if ctx.is_null() {
        return INVALID_ARGUMENT;
    }
    boundary(|| {
        let run = || -> crate::Result<i32> {
            let _apartment = if apartment {
                Some(Apartment::new()?)
            } else {
                None
            };
            // SAFETY: ABI callers serialize all uses and retain the context until destroy.
            work(unsafe { &mut *(ctx as *mut Context) })
        };
        run().unwrap_or(FAILED)
    })
}

#[no_mangle]
pub extern "system" fn itu_abi_version() -> u32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "system" fn itu_refresh_automatic() -> i32 {
    boundary(|| {
        let run = || -> crate::Result<()> {
            let _apartment = Apartment::new()?;
            process::stage_automatic(&package::settings_path()?)
        };
        run().map_or(FAILED, |()| OK)
    })
}

#[no_mangle]
pub extern "system" fn itu_start_automatic(show: i32) -> i32 {
    boundary(|| {
        let run = || -> crate::Result<bool> {
            let _apartment = Apartment::new()?;
            process::start_automatic(package::settings_path()?, show)
        };
        run().map_or(FAILED, |committed| if committed { OK } else { NO_UPDATE })
    })
}

/// # Safety
/// `out` must point to a writable caller-owned pointer slot.
#[no_mangle]
pub unsafe extern "system" fn itu_create(abi: u32, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the caller provides a writable pointer slot.
    unsafe {
        out.write(std::ptr::null_mut());
    }
    if abi != ABI_VERSION {
        return INVALID_ARGUMENT;
    }
    boundary(|| {
        let context = Box::new(Engine::new(WindowsPlatform::new()));
        // SAFETY: the caller owns this slot and receives unique context ownership.
        unsafe {
            out.write(Box::into_raw(context) as _);
        }
        OK
    })
}

/// # Safety
/// `ctx` is null or a live, exclusively borrowed ABI context.
#[no_mangle]
pub unsafe extern "system" fn itu_check(ctx: *mut c_void) -> i32 {
    // SAFETY: forwards the caller's context contract.
    unsafe {
        with_context(ctx, true, |c| {
            c.check().map(|u| if u.is_some() { OK } else { NO_UPDATE })
        })
    }
}

/// # Safety
/// Buffers are caller-owned, writable for their declared sizes, and do not alias the context.
#[no_mangle]
pub unsafe extern "system" fn itu_version(
    ctx: *mut c_void,
    buffer: *mut u8,
    capacity: usize,
    required: *mut usize,
) -> i32 {
    if required.is_null() || (buffer.is_null() && capacity != 0) {
        return INVALID_ARGUMENT;
    }
    // SAFETY: required points to a writable caller slot.
    unsafe {
        required.write(0);
    }
    // SAFETY: forwards the caller's context and buffer contracts.
    unsafe {
        with_context(ctx, false, |c| {
            let Some(update) = c.update() else {
                return Ok(NO_UPDATE);
            };
            Ok(copy_text(
                &update.version.full(),
                buffer,
                capacity,
                required,
            ))
        })
    }
}

unsafe fn copy_text(text: &str, buffer: *mut u8, capacity: usize, required: *mut usize) -> i32 {
    // SAFETY: callers validate the output slots and buffer capacity.
    unsafe {
        required.write(text.len() + 1);
        if capacity < text.len() + 1 {
            return BUFFER_TOO_SMALL;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), buffer, text.len());
        buffer.add(text.len()).write(0);
    }
    OK
}

/// # Safety
/// `ctx` is null or a live, exclusively borrowed ABI context.
#[no_mangle]
pub unsafe extern "system" fn itu_prepare(ctx: *mut c_void) -> i32 {
    // SAFETY: forwards the caller's context contract.
    unsafe { with_context(ctx, true, |c| c.prepare().map(|_| OK)) }
}
/// # Safety
/// `ctx` is null or a live, exclusively borrowed ABI context.
#[no_mangle]
pub unsafe extern "system" fn itu_start(ctx: *mut c_void) -> i32 {
    // SAFETY: forwards the caller's context contract.
    unsafe { with_context(ctx, true, |c| c.start().map(|_| OK)) }
}
/// # Safety
/// `ctx` is null or a live, exclusively borrowed ABI context.
#[no_mangle]
pub unsafe extern "system" fn itu_commit(ctx: *mut c_void) -> i32 {
    // SAFETY: forwards the caller's context contract.
    unsafe { with_context(ctx, false, |c| c.commit().map(|_| OK)) }
}
/// # Safety
/// `ctx` is null or a live, exclusively borrowed ABI context.
#[no_mangle]
pub unsafe extern "system" fn itu_cancel(ctx: *mut c_void) -> i32 {
    // SAFETY: forwards the caller's context contract.
    unsafe {
        with_context(ctx, false, |c| {
            c.cancel();
            Ok(OK)
        })
    }
}
/// # Safety
/// `ctx` is null or uniquely owned, live, and will never be used again.
#[no_mangle]
pub unsafe extern "system" fn itu_destroy(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = boundary(|| {
            // SAFETY: ownership of the original Box is transferred back exactly once.
            unsafe {
                drop(Box::from_raw(ctx as *mut Context));
            }
            OK
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn u9_caller_buffer_is_sized_including_nul_and_never_partially_written() {
        let mut bytes = [0xabu8; 16];
        let mut required = 0;
        // SAFETY: both buffers are owned by this test and declared accurately.
        unsafe {
            assert_eq!(
                copy_text("0.3.3301.0", bytes.as_mut_ptr(), 2, &mut required),
                BUFFER_TOO_SMALL
            );
            assert_eq!(required, 11);
            assert_eq!(bytes, [0xab; 16]);
            assert_eq!(
                copy_text("0.3.3301.0", bytes.as_mut_ptr(), 16, &mut required),
                OK
            );
            assert_eq!(&bytes[..11], b"0.3.3301.0\0");
        }
    }
}
