// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

pub mod automatic;
pub mod deployment;
pub mod engine;
pub mod ffi;
pub mod helper_trust;
pub mod isolation;
mod launch_gate;
mod network;
pub mod package;
pub mod policy;
pub mod process;
mod relaunch;
pub mod windows_adapter;

pub type Result<T> = std::result::Result<T, String>;
