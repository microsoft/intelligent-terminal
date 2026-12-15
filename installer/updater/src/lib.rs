// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

pub mod deployment;
pub mod engine;
pub mod ffi;
pub mod helper_trust;
pub mod isolation;
mod network;
pub mod package;
pub mod policy;
pub mod process;
pub mod windows_adapter;

pub type Result<T> = std::result::Result<T, String>;
