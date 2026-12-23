# RustInLuau (RIL)

RustInLuau (`rsluau`) is a compiler written in Rust that turns Rust-style `.rsluau` code into plain `--!strict` `--!native` Luau.

I wanted Luau to feel closer to Rust without dragging in a heavy WASM runtime or unreadable bytecode output. If you've spent a year or so writing Luau (or Roblox scripts) and keep running into silent `nil` bugs, messy tables, or GC spikes in hot loops, this gives you most of Rust's static checks and speed while spitting out Luau you can actually read.

Want to build it, run examples, or check the CLI commands? See [Usage.md](./Usage.md). You can also browse compiled `.rsluau` -> `.luau` examples on the [Code Preview page](https://nguyenngotanhoang.github.io/RustInLuau-RIL-/) or check the raw [Benchmark Verification report](./benchmarks/BENCHMARKS.md).

See the [update log](./CHANGELOG.md) and [project commands](./Usage.md#project-commands).

## How it actually works

You write `.rsluau` with structs, enums, exhaustive `match`, traits, generics, `Option`/`Result` with `?`, closures, and RAII `Drop`. The compiler type-checks everything ahead of time, runs an ownership and borrow pass, folds constants, monomorphizes generics, fuses iterator chains into single `for` loops, strips dead functions, and writes out a `.luau` file with zero external runtime dependencies.

Two parts matter most for speed on Luau's native codegen:

- `#[packed]` structs and `BufferVec<T>` store fields in one contiguous Luau `buffer` at fixed byte offsets; hot loops also hoist the buffer pointer and stride offset automatically so `particles[i].x += particles[i].vx * dt` compiles straight to `buffer.readf32` / `buffer.writef32` with no table allocations.
- Chained iterators like `(1..=100).filter(|x| x % 2 == 0).map(|x| x * x).sum()` fuse into a single flat numeric `for` loop instead of allocating intermediate arrays and closures.

On a 20,000-particle physics loop (100 steps, 2M updates) tested with `luau --codegen` on ARM64, `#[packed]` `BufferVec` finished in ~60 ms median (~49 ms idle) with ~682 KB of heap compared to ~241 ms median (~206 ms idle) and ~6.3 MB for `--!native` Luau tables (and ~455 ms in the plain VM). On x86_64 it was ~20 ms vs ~49 ms. Full multi-run logs, generated `.luau` SHA-256 hashes, and caveats are in [benchmarks/BENCHMARKS.md](./benchmarks/BENCHMARKS.md), or re-run it yourself with `bash benchmarks/run_benchmarks.sh`.

## Learning curve without hitting a wall

Rust's borrow checker can be rough if you're coming straight from Luau, so `rsluau` splits safety into three modes you can flip per file (`#![safety(...)]`) or via `--safety=...`:

- `easy` checks static types, `let` vs `let mut`, exhaustive `match`, trait bounds, and `?`, while skipping move and borrow errors.
- `ergonomic` (the default) adds move tracking and use-after-move checks without making you write explicit `'a` lifetimes.
- `strict` turns on `&T` / `&mut T` borrow checking with non-lexical lifetimes, catches double `&mut` aliasing, and blocks returning references to local variables.

## What this isn't

It's not a drop-in `rustc` replacement, and you can't pull arbitrary crates off crates.io; it's a standalone compiler covering roughly 90% of day-to-day Rust syntax aimed specifically at Luau CLI and Roblox Studio (`extern "luau"` and `use roblox::*;` map directly to `Vector3`, `CFrame`, `Instance`, `task`, and `workspace`).

For installation, CLI commands (`build`, `run`, `inspect`, `watch`, `bench`, `repl`, `check`, `explain`, `init`), and examples, head to [Usage.md](./Usage.md).

## Optional tools

Use [the optimization guide](./Usage.md) for `-O3` range specialization and [the editor setup](./Usage.md#optional-language-server) for `rsluau-lsp`. The [benchmark comparison](./benchmarks/BENCHMARKS.md#range-specialization-on-x86_64) includes the raw measurements.

## License

Apache-2.0. See [LICENSE](./LICENSE).
