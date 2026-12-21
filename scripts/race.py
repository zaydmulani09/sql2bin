import os
import shutil
import subprocess
import sys
import threading
import time

FONT = {
    "0": ["█████", "█   █", "█   █", "█   █", "█████"],
    "1": ["  █  ", " ██  ", "  █  ", "  █  ", " ███ "],
    "2": ["█████", "    █", "█████", "█    ", "█████"],
    "3": ["█████", "    █", " ████", "    █", "█████"],
    "4": ["█   █", "█   █", "█████", "    █", "    █"],
    "5": ["█████", "█    ", "█████", "    █", "█████"],
    "6": ["█████", "█    ", "█████", "█   █", "█████"],
    "7": ["█████", "    █", "   █ ", "  █  ", "  █  "],
    "8": ["█████", "█   █", "█████", "█   █", "█████"],
    "9": ["█████", "█   █", "█████", "    █", "█████"],
    ".": ["   ", "   ", "   ", "   ", " █ "],
    " ": ["  ", "  ", "  ", "  ", "  "],
    "s": ["     ", " ████", " █   ", "  ██ ", "███  "],
}


def big(text):
    rows = ["", "", "", "", ""]
    for ch in text:
        g = FONT.get(ch, FONT["."])
        for i in range(5):
            rows[i] += g[i] + " "
    return rows


def main():
    sep = sys.argv.index("--")
    title = " ".join(sys.argv[1:sep])
    cmd = sys.argv[sep + 1:]
    out = {}

    def work():
        r = subprocess.run(cmd, capture_output=True, text=True)
        out["r"] = r

    sys.stdout.write("\033[2J\033[H\033[?25l")
    sys.stdout.write(f"\033[1m{title}\033[0m\n")
    width = shutil.get_terminal_size((80, 24)).columns
    shown = os.environ.get("RACE_SHOW", " ".join(cmd))
    sys.stdout.write("\033[2m$ " + shown[: width - 3] + "\033[0m\n\n")
    sys.stdout.flush()
    t0 = time.time()
    th = threading.Thread(target=work)
    th.start()
    while th.is_alive():
        el = time.time() - t0
        rows = big(f"{el:.1f}s")
        sys.stdout.write("\033[4;1H" + "\n".join("\033[33m" + r + "\033[0m\033[K" for r in rows) + "\n")
        sys.stdout.flush()
        time.sleep(0.05)
    el = time.time() - t0
    rows = big(f"{el:.2f}s ")
    sys.stdout.write("\033[4;1H" + "\n".join("\033[32;1m" + r + "\033[0m\033[K" for r in rows) + "\n\n")
    r = out["r"]
    sys.stdout.write(r.stdout)
    if r.returncode != 0:
        sys.stdout.write(r.stderr)
    sys.stdout.write("\033[?25h")
    sys.stdout.flush()


if __name__ == "__main__":
    main()
