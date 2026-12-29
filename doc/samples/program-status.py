"""Simulated release. No build or deployment commands are run."""

import base64
import sys
import time


def show_stage(state, label, percent):
    msg = base64.b64encode(label.encode("utf-8")).decode("ascii")
    fields = {"working": f":progress={percent}", "blocked": ":kind=permission"}
    print(f"\033]7501;id=release-demo:state={state}{fields.get(state, '')}:msg={msg}\033\\", end="")

    filled = percent // 5
    bar = "#" * filled + "-" * (20 - filled)
    print("\033[H\033[J\033[1mRelease preview\033[0m  /  simulation\n")
    print(f"[{bar}] {percent}%\n{state} | {label}\n", flush=True)


def run_preview():
    for percent in range(0, 80, 5):
        show_stage("working", "Building" if percent < 40 else "Running tests", percent)
        time.sleep(0.3)
    show_stage("blocked", "Publish the preview?", 80)
    answer = input("[y] Publish  [f] Simulate failure  [Enter] Skip: ").lower()
    if answer == "y":
        show_stage("working", "Publishing preview", 90)
        time.sleep(1)
        show_stage("done", "Preview published", 100)
    elif answer == "f":
        show_stage("error", "Publish failed", 80)
    else:
        show_stage("done", "Tests passed; publish skipped", 100)


if __name__ == "__main__":
    if not sys.stdout.isatty():
        sys.exit("Run this demo in an interactive terminal.")
    clear = "\033]7501;id=release-demo:state=clear\033\\"
    print("\033[?1049h", end="")
    try:
        while True:
            print(clear, end="")
            run_preview()
            if input("[r] Replay  [Enter] Clear and exit: ").lower() != "r":
                break
    except (KeyboardInterrupt, EOFError):
        sys.exit(1)
    finally:
        print(clear + "\033[?1049l", end="", flush=True)
