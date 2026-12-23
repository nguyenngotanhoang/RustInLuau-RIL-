# Benchmarks

Every number reported for `rsluau` comes directly from running [run_benchmarks.sh](./run_benchmarks.sh) against the standalone `luau` CLI binary. Nothing is mocked, pre-computed, or hand-edited after compilation.

## Reproduce it yourself

You need `rsluau` (built from this repo or downloaded from [Releases](https://github.com/nguyenngotanhoang/RustInLuau-RIL-/releases)) and `luau` on your `PATH`:

```bash
git clone https://github.com/nguyenngotanhoang/RustInLuau-RIL-.git
cd RustInLuau-RIL-
bash benchmarks/run_benchmarks.sh
```

The script compiles both `.rsluau` inputs with `rsluau build ... -O2 --stats`, runs the plain Luau baselines and the compiled `rsluau` outputs in the same session, and prints wall-clock time (`os.clock()`), Lua heap usage (`gcinfo()`), and a deterministic checksum so you can confirm every implementation computes the exact same result.

If you want to inspect the exact `.luau` emitted by the compiler or verify it with `luau-analyze`, run:

```bash
rsluau inspect examples/03_packed_ecs_and_iterators.rsluau -O2 --annotate
rsluau check examples/03_packed_ecs_and_iterators.rsluau --all-modes
```

## Range specialization on x86_64

The baseline is commit `1e556ed` on `main`. Both compiler binaries were built in release mode with Rust 1.85.1. The measurements below use Luau 0.751 on Linux x86_64. The two inputs come from [run_benchmarks.sh](./run_benchmarks.sh).

Each cell reports the median of 15 runs in milliseconds. The harness discards one warm-up per configuration, rotates the order of the three builds and launches a fresh Luau process for every sample. The program measures the loop with `os.clock()`. The heap column is the rounded `gcinfo()` reading after the workload for all three builds. It does not measure peak process memory.

| Workload | Runtime | Main O2 | Updated O2 | Updated O3 | Heap (KB) |
| --- | --- | ---: | ---: | ---: | ---: |
| Filter, map and sum | VM | 14.87 | 14.44 | 4.24 | 54 |
| Filter, map and sum | Native | 5.33 | 5.01 | 2.23 | 54 |
| Particle updates | VM | 298.13 | 284.16 | 289.38 | 682 |
| Particle updates | Native | 31.59 | 31.38 | 28.66 | 682 |

On the iterator workload, O3 visits only the 100,000 even values per pass. The native median was 2.39 times faster than the baseline and the VM median was 3.51 times faster. The particle workload emitted the same executable Luau in all three configurations. Its timing differences reflect measurement variability. Both O2 builds produced identical Luau for each workload.

All 180 recorded samples matched the expected printed values, `12500125000` for the iterator total and `10.800` for the particle checksum. See [the individual measurements](./compare.csv). These results apply to these two workloads on this host. Mobile and Studio performance can differ.

To repeat the comparison, build the baseline and candidate in separate directories. Run the following from the candidate checkout with Python 3, `luau` and `luau-analyze` available. The CSV labels come from the compiler options passed by the harness.

```bash
cargo build --locked --release
python3 benchmarks/compare.py /path/to/baseline/target/release/rsluau target/release/rsluau --runs 15 > measurements.csv
```

## Test environments

- **Primary (verified for `rsluau 0.2.0`):** Android 15 (Linux kernel `6.6.118-android15`, `aarch64`, 8-core ARM64), compiled with `rustc 1.100.0`, run with `luau` and `luau --codegen` (ARM64 native JIT).
- **Secondary reference (`rsluau 0.1.0`, prior to loop buffer hoisting):** Ubuntu 24.04 (`x86_64`), `luau` and `luau --codegen` (x86_64 native JIT).

Mobile CPUs scale frequency aggressively between bursts, so single-run timings fluctuate. Below are three consecutive back-to-back runs recorded on ARM64 with `rsluau 0.2.0`, along with the median across those three runs.

## Summary (ARM64, 3 consecutive runs, `rsluau 0.2.0`)

### Benchmark 1: 20,000 Particles x 100 physics steps (2,000,000 updates)

| Implementation | Run 1 | Run 2 | Run 3 | Median | Heap (`gcinfo`) | Checksum |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Luau tables (`luau` VM, `-O2`) | 365.59 ms | 455.04 ms | 454.52 ms | **454.52 ms** | ~6304 KB | `10.800` |
| Luau tables (`luau --codegen`, `--!native -O2`) | 272.12 ms | 227.33 ms | 241.43 ms | **241.43 ms** | ~6304 KB | `10.800` |
| `rsluau -O2` (`#[packed]` + loop hoist, `--codegen`) | 58.73 ms | 66.27 ms | 60.00 ms | **60.00 ms** | **~682 KB** | `10.800` |

- Speedup vs `--!native` Luau tables (median): **4.02x faster** (7.58x faster than the plain VM).
- Memory reduction: **9.2x less heap** (~682 KB vs ~6304 KB, one contiguous `buffer` of `20,000 * 32 = 640,000` bytes instead of 20,000 heap tables).
- Earlier idle ARM64 run on the same device hit `49.05 ms` vs `206.51 ms` (`4.21x`). Earlier `x86_64` run (Ubuntu 24.04) measured `20.37 ms` vs `49.02 ms` native tables (`99.77 ms` VM), with the same `~685 KB` vs `~6304 KB` heap split.

### Benchmark 2: Functional pipeline (5 x 200,000 items: `filter -> map -> sum`)

| Implementation | Run 1 | Run 2 | Run 3 | Median | Heap (`gcinfo`) | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Luau functional (`filter`/`map`/`sum` tables, `--codegen`) | 145.03 ms | 140.19 ms | 133.85 ms | **140.19 ms** | ~10402 to ~11964 KB | `12500125000` |
| `rsluau -O2` (fused iterator loop, `--codegen`) | 7.79 ms | 14.23 ms | 6.70 ms | **7.79 ms** | **~54 KB** | `12500125000` |

- Speedup vs idiomatic functional Luau helpers (median): **18.0x faster**.
- Memory reduction: **zero intermediate arrays allocated** (~54 KB baseline VM heap vs ~10 to ~12 MB of temporary tables).
- Earlier idle ARM64 run hit `4.86 ms` vs `138.97 ms`. Earlier `x86_64` run hit `3.14 ms` vs `45.66 ms`.

## Raw terminal log

Unedited output from running `bash benchmarks/run_benchmarks.sh` three times in a row on Android 15 `aarch64` with `rsluau 0.2.0`:

```text
================ RUN 1 ================
[rsluau] safety=strict | -O2 | 3.04ms | folded=1 | mono=0 | fused_iters=0 | hoisted_loops=1 | dce_pruned=1 | packed=1
Compiled .../ecs_rsluau.rsluau -> .../ecs_rsluau.luau (safety=strict, -O2, 3.04 ms, 2369 bytes)
[rsluau] safety=strict | -O2 | 0.69ms | folded=0 | mono=0 | fused_iters=1 | hoisted_loops=0 | dce_pruned=0 | packed=0
Compiled .../iter_rsluau.rsluau -> .../iter_rsluau.luau (safety=strict, -O2, 0.69 ms, 477 bytes)

=== BENCHMARK 1: 20,000 Particles x 100 Physics Steps (2M updates) ===
Luau tables (VM)           :  365.59 ms | heap ~6304 KB | checksum=10.800
Luau tables (--!native)    :  272.12 ms | heap ~6304 KB | checksum=10.800
rsluau -O2 #[packed]+hoist :   58.73 ms | heap ~682 KB | checksum=10.800

=== BENCHMARK 2: Functional Pipeline (5 x 200,000 items: filter -> map -> sum) ===
Luau functional pipeline   :  145.03 ms | heap ~11964 KB | total=12500125000
rsluau -O2 fused iterator  :    7.79 ms | heap ~54 KB | total=12500125000

================ RUN 2 ================
[rsluau] safety=strict | -O2 | 2.07ms | folded=1 | mono=0 | fused_iters=0 | hoisted_loops=1 | dce_pruned=1 | packed=1
Compiled .../ecs_rsluau.rsluau -> .../ecs_rsluau.luau (safety=strict, -O2, 2.07 ms, 2369 bytes)
[rsluau] safety=strict | -O2 | 1.29ms | folded=0 | mono=0 | fused_iters=1 | hoisted_loops=0 | dce_pruned=0 | packed=0
Compiled .../iter_rsluau.rsluau -> .../iter_rsluau.luau (safety=strict, -O2, 1.29 ms, 477 bytes)

=== BENCHMARK 1: 20,000 Particles x 100 Physics Steps (2M updates) ===
Luau tables (VM)           :  455.04 ms | heap ~6304 KB | checksum=10.800
Luau tables (--!native)    :  227.33 ms | heap ~6304 KB | checksum=10.800
rsluau -O2 #[packed]+hoist :   66.27 ms | heap ~682 KB | checksum=10.800

=== BENCHMARK 2: Functional Pipeline (5 x 200,000 items: filter -> map -> sum) ===
Luau functional pipeline   :  140.19 ms | heap ~11964 KB | total=12500125000
rsluau -O2 fused iterator  :   14.23 ms | heap ~54 KB | total=12500125000

================ RUN 3 ================
[rsluau] safety=strict | -O2 | 0.96ms | folded=1 | mono=0 | fused_iters=0 | hoisted_loops=1 | dce_pruned=1 | packed=1
Compiled .../ecs_rsluau.rsluau -> .../ecs_rsluau.luau (safety=strict, -O2, 0.96 ms, 2369 bytes)
[rsluau] safety=strict | -O2 | 0.66ms | folded=0 | mono=0 | fused_iters=1 | hoisted_loops=0 | dce_pruned=0 | packed=0
Compiled .../iter_rsluau.rsluau -> .../iter_rsluau.luau (safety=strict, -O2, 0.66 ms, 477 bytes)

=== BENCHMARK 1: 20,000 Particles x 100 Physics Steps (2M updates) ===
Luau tables (VM)           :  454.52 ms | heap ~6304 KB | checksum=10.800
Luau tables (--!native)    :  241.43 ms | heap ~6304 KB | checksum=10.800
rsluau -O2 #[packed]+hoist :   60.00 ms | heap ~682 KB | checksum=10.800

=== BENCHMARK 2: Functional Pipeline (5 x 200,000 items: filter -> map -> sum) ===
Luau functional pipeline   :  133.85 ms | heap ~10402 KB | total=12500125000
rsluau -O2 fused iterator  :    6.70 ms | heap ~54 KB | total=12500125000
```

## Exact generated `.luau` (verified with `luau-analyze`)

Both generated files pass `luau-analyze` with 0 errors and 0 warnings. You can check the SHA-256 hashes against your own build using `rsluau build -O2`:

- `ecs_rsluau.luau` (`2369 bytes`): `09c9953461e8fc6342d76675bca72bb7a2ff2bbd1db622bc093981e7cd1df121`
- `iter_rsluau.luau` (`477 bytes`): `dda0c9b2f391e7c459f0702eede766ef0a5d42d77a645c18fb96a0815841e010`

### Benchmark 1 emitted Luau (`ecs_rsluau.luau`)

Notice lines 41-50: the compiler hoists `particles.buf` out of the inner loop and computes `_i_off = i * 32` once per iteration, turning struct field updates into flat `buffer.readf32` / `buffer.writef32` instructions.

```luau
--!strict
--!native
--!optimize 2
-- Generated by RustInLuau (rsluau) | safety=strict | -O2

export type BufferVec = { buf: buffer, len: number, cap: number, stride: number }
local function _rs_bufvec_new(stride: number, cap: number): BufferVec
	local c = if cap > 0 then cap else 16
	return { buf = buffer.create(c * stride), len = 0, cap = c, stride = stride }
end
local function _rs_bufvec_grow(bv: BufferVec)
	local newCap = bv.cap * 2
	local newBuf = buffer.create(newCap * bv.stride)
	buffer.copy(newBuf, 0, bv.buf, 0, bv.len * bv.stride)
	bv.buf = newBuf
	bv.cap = newCap
end

export type Particle = buffer

local function main()
	local n: number = 20000
	local t0: number = os.clock()
	local particles: BufferVec = _rs_bufvec_new(32, n)
	for i = 0, n - 1 do
		local fi: number = i
		if particles.len >= particles.cap then _rs_bufvec_grow(particles) end
		local _off_1: number = particles.len * 32
		buffer.writef32(particles.buf, _off_1, fi * 0.01)
		buffer.writef32(particles.buf, _off_1 + 4, 10.0)
		buffer.writef32(particles.buf, _off_1 + 8, 0.0)
		buffer.writef32(particles.buf, _off_1 + 12, 1.5)
		buffer.writef32(particles.buf, _off_1 + 16, -0.5)
		buffer.writef32(particles.buf, _off_1 + 20, 0.25)
		buffer.writef32(particles.buf, _off_1 + 24, 10.0)
		buffer.writeu8(particles.buf, _off_1 + 28, 1)
		particles.len += 1
	end
	local dt: number = 0.016
	for _step = 0, 99 do
		local _particles_buf: buffer = particles.buf
		for i = 0, particles.len - 1 do
			local _i_off: number = i * 32
			if buffer.readu8(_particles_buf, _i_off + 28) == 1 then
				buffer.writef32(_particles_buf, _i_off, buffer.readf32(_particles_buf, _i_off) + buffer.readf32(_particles_buf, _i_off + 12) * dt)
				buffer.writef32(_particles_buf, _i_off + 4, buffer.readf32(_particles_buf, _i_off + 4) + buffer.readf32(_particles_buf, _i_off + 16) * dt)
				buffer.writef32(_particles_buf, _i_off + 8, buffer.readf32(_particles_buf, _i_off + 8) + buffer.readf32(_particles_buf, _i_off + 20) * dt)
				buffer.writef32(_particles_buf, _i_off + 24, buffer.readf32(_particles_buf, _i_off + 24) - dt)
			end
		end
	end
	local dt_ms: number = (os.clock() - t0) * 1000.0
	local kb: number = gcinfo()
	print(string.format("rsluau -O2 #[packed]+hoist : %7.2f ms | heap ~%.0f KB | checksum=%.3f", dt_ms, kb, buffer.readf32(particles.buf, 0) + buffer.readf32(particles.buf, 639992)))
end

main()
```

### Benchmark 2 emitted Luau (`iter_rsluau.luau`)

`(1..=200000).filter(|x| x % 2 == 0).map(|x| (x as f64) * 0.25).sum()` collapses to a 4-line numeric loop with zero closures and zero temporary tables:

```luau
--!strict
--!native
--!optimize 2
-- Generated by RustInLuau (rsluau) | safety=strict | -O2

local function main()
	local t0: number = os.clock()
	local total: number = 0.0
	for _round = 0, 4 do
		local s: number = 0
		for _it_1 = 1, 200000 do
			if _it_1 % 2 ~= 0 then continue end
			s += _it_1 * 0.25
		end
		total += s
	end
	print(string.format("rsluau -O2 fused iterator  : %7.2f ms | heap ~%.0f KB | total=%.0f", (os.clock() - t0) * 1000.0, gcinfo(), total))
end

main()
```

## Fair caveats

Read these before extrapolating the numbers to an entire game:

1. **You can write hand-tuned `buffer` Luau by hand and get the same speed.** `rsluau` does not change the Luau VM or native JIT; it emits the `buffer.readf32`/`buffer.writef32` and flat-loop code automatically so you keep typed struct syntax (`particles[i].x += ...`) and iterator chains without maintaining manual byte offsets.
2. **A hand-written Luau `for` loop matches Benchmark 2.** Benchmark 2 compares Rust-style chained iterators against idiomatic `filter`/`map`/`sum` array helpers in Luau. A manual `for` loop in Luau runs at the same speed as `iter_rsluau.luau` because `rsluau` compiles the chain into that exact loop.
3. **Engine-bound Roblox work is unaffected.** Calls into Roblox C++ APIs (`Instance.new`, physics raycasts, rendering draw calls, `RemoteEvent` network latency) spend time inside the engine, not in Luau table lookups. `rsluau` helps CPU-bound simulation, ECS loops, pathfinding, math kernels, and reducing GC pressure from short-lived tables.
4. **No magic 100x claims.** Real gains on data-heavy loops land around 2.5x to 4.5x over `--!native` Luau tables (and ~9x lower heap) depending on CPU architecture, struct size, and cache behavior.
