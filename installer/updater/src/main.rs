// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

fn main() {
    if let Err(error) = terminal_update::process::helper_main() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
