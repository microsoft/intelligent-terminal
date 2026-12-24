// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::Result;
use std::path::Path;

pub trait Deployment {
    fn add(&mut self, bundle: &Path) -> Result<()>;
}
pub fn finish(allowed: bool, bundle: &Path, deployment: &mut dyn Deployment) -> Result<()> {
    if !allowed {
        return Err("update was not committed and released by parent".into());
    }
    deployment.add(bundle)
}

pub struct WindowsDeployment;
impl Deployment for WindowsDeployment {
    fn add(&mut self, bundle: &Path) -> Result<()> {
        crate::package::deploy(bundle)
    }
}
