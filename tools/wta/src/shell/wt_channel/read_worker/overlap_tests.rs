// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::*;

#[tokio::test]
async fn overlapping_slow_reads_share_only_the_in_flight_snapshot() {
    let worker = ReadWorker::default();
    let read = || {
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"while ($null -ne ($id = [Console]::ReadLine())) {
                if ($id -eq '2' -or $id -eq '3') { Start-Sleep -Milliseconds 1200 }
                [Console]::WriteLine('{"id":' + $id + ',"result":{"pid":' + $PID + ',"seq":' + $id + '}}')
            }"#,
        ]);
        worker.request(cmd, Duration::from_secs(2))
    };
    let warm = read().await.unwrap();
    let (first, second) = tokio::join!(read(), read());
    let next = read().await.unwrap();
    let first = first.unwrap();
    assert_eq!(second.unwrap(), first);
    assert_eq!(first["pid"], warm["pid"]);
    assert_eq!(next["pid"], warm["pid"]);
    assert_ne!(next["seq"], first["seq"]);
}
