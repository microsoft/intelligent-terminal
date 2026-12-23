// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;

#[tokio::test]
async fn staggered_reads_can_share_a_sample_taken_after_both_arrived() {
    let worker = ReadWorker::default();
    let read = || {
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"while ($null -ne ($id = [Console]::ReadLine())) {
                if ($id -eq '2' -or $id -eq '3') { Start-Sleep -Milliseconds 1200 }
                $tick = [Diagnostics.Stopwatch]::GetTimestamp()
                [Console]::WriteLine('{"id":' + $id + ',"sample_qpc":' + $tick + ',"result":' + $id + '}')
            }"#,
        ]);
        worker.request(cmd, Duration::from_secs(2))
    };
    read().await.unwrap();
    let (first, second) = tokio::join!(read(), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        read().await
    });
    let first = first.unwrap();
    assert_eq!(second.unwrap(), first);
    assert_ne!(read().await.unwrap(), first);
}
