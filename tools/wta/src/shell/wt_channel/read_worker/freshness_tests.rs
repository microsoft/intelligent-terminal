// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;

#[tokio::test]
async fn request_after_sampling_does_not_reuse_an_older_snapshot() {
    let sampled = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let changed = sampled.with_extension("changed");
    let worker = ReadWorker::default();
    let read = || {
        let mut cmd = Command::new("powershell.exe");
        cmd.env("CHANGED", &changed).env("SAMPLED", &sampled);
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"while ($null -ne ($id = [Console]::ReadLine())) {
                $value = if ([IO.File]::Exists($env:CHANGED)) { 2 } else { 1 }
                if ($value -eq 1) {
                    [IO.File]::WriteAllText($env:SAMPLED, $id)
                    while (![IO.File]::Exists($env:CHANGED)) { Start-Sleep -Milliseconds 10 }
                }
                [Console]::WriteLine('{"id":' + $id + ',"result":' + $value + '}')
            }"#,
        ]);
        worker.request(cmd, Duration::from_secs(5))
    };
    let after_sample = async {
        while !sampled.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&changed, "").unwrap();
        read().await
    };
    let result = timeout(Duration::from_secs(10), async {
        tokio::join!(read(), after_sample)
    })
    .await;
    let _ = std::fs::remove_file(&sampled);
    let _ = std::fs::remove_file(&changed);
    let (first, second) = result.unwrap();
    assert_eq!(first.unwrap(), 1);
    assert_eq!(second.unwrap(), 2);
}
