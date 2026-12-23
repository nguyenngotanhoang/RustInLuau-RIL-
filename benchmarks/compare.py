import argparse
import csv
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile


def command(*args):
    proc = subprocess.run(args, capture_output=True, text=True, timeout=60)
    if proc.returncode:
        raise RuntimeError(f"{args} failed\n{proc.stdout}\n{proc.stderr}")
    return proc


def compare(src, work, compilers, runs, writer):
    pattern = re.compile(r"([\d.]+) ms \| heap ~([\d.]+) KB \| (checksum|total)=([\d.]+)")
    files = {}
    for name, binary, level in compilers:
        output = work / f"{name}.luau"
        command(binary, "build", src, level, "-o", output)
        analysis = command("luau-analyze", output)
        if analysis.stdout or analysis.stderr:
            raise RuntimeError(analysis.stdout + analysis.stderr)
        files[name] = output

    expected = {"ecs": ("checksum", "10.800"), "iter": ("total", "12500125000")}[src.stem]
    for mode, opts in (("vm", []), ("native", ["--codegen"])):
        measurements = {name: [] for name in files}
        for trial in range(runs + 1):
            order = list(files)
            offset = trial % len(order)
            for name in order[offset:] + order[:offset]:
                result = command("luau", *opts, files[name])
                match = pattern.search(result.stdout)
                if not match or match.groups()[2:] != expected:
                    raise RuntimeError(f"{src.stem} {name} {mode} failed: {result.stdout}")
                if trial:
                    ms, heap, _, value = match.groups()
                    measurements[name].append((float(ms), float(heap)))
                    writer.writerow([src.stem, mode, name, trial, ms, heap, value])
        for name, samples in measurements.items():
            ms, heap = map(statistics.median, zip(*samples))
            print(f"{src.stem} {mode} {name} {ms:.2f} ms {heap:.0f} KB", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--runs", type=int, default=15)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    compilers = [
        ("base_O2", args.baseline.resolve(), "-O2"),
        ("update_O2", args.candidate.resolve(), "-O2"),
        ("update_O3", args.candidate.resolve(), "-O3"),
    ]
    script = Path(__file__).with_name("run_benchmarks.sh").read_text(encoding="utf-8")
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["workload", "runtime", "compiler", "run", "ms", "heap_kb", "result"])
    with tempfile.TemporaryDirectory() as tmp:
        for name in ("ecs", "iter"):
            src = Path(tmp) / f"{name}.rsluau"
            marker = f'''cat > "$WORK/{name}_rsluau.rsluau" <<'EOF'\n'''
            body = script.split(marker, 1)[1].split("\nEOF\n", 1)[0]
            src.write_text(body + "\n", encoding="utf-8")
            compare(src, Path(tmp), compilers, args.runs, writer)


if __name__ == "__main__":
    main()
