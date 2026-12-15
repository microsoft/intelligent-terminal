// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use crate::Result;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signature {
    Unsigned,
    Valid([u8; 32]),
    Invalid,
}

pub fn authorize(caller: Signature, helper: Signature) -> Result<()> {
    match (caller, helper) {
        (Signature::Unsigned, Signature::Unsigned | Signature::Valid(_)) => Ok(()),
        (Signature::Valid(a), Signature::Valid(b)) if a == b => Ok(()),
        _ => Err("updater signature does not satisfy installed caller trust".into()),
    }
}
