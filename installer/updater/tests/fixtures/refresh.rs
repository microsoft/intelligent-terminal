// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::{env, fs, path::Path, thread, time::Duration};

fn main() {
    assert_eq!(
        env::args().skip(1).collect::<Vec<_>>(),
        ["hooks", "refresh-copilot-marketplace"]
    );
    for _ in 0..250 {
        if Path::new("release").exists() {
            fs::write("finished", []).unwrap();
            std::process::exit(1); // Repair failure is advisory.
        }
        thread::sleep(Duration::from_millis(20));
    }
}
