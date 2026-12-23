# Usage Guide

Everything you need to build `rsluau`, compile `.rsluau` files to Luau, and work with either the standalone Luau CLI or Roblox Studio.

## Requirements

- Rust toolchain (`rustc` 1.75+ and `cargo`); `rsluau` has zero external crate dependencies, so builds stay fast and offline-friendly.
- `luau` and `luau-analyze` in your `PATH` (only needed for `rsluau run`, `rsluau bench`, `rsluau repl`, and `--luau-analyze`).

## Building `rsluau`

Clone the repo and compile a release binary:

```bash
cargo build --release
```

That puts the binary at `target/release/rsluau`. Copy it somewhere on your `PATH` (like `~/.local/bin/rsluau`) if you want to call `rsluau` from anywhere.

If you're compiling on Android inside `/sdcard` (which is mounted `noexec`), point Cargo's target directory at internal storage instead:

```bash
CARGO_TARGET_DIR="$HOME/.cache/cargo-target/RustInLuau" cargo build --release
cp "$HOME/.cache/cargo-target/RustInLuau/release/rsluau" "$PREFIX/bin/rsluau"
```

## Quick Start

Try running the bundled examples in `examples/`:

```bash
# Enums, exhaustive match, guards, Result & ?
rsluau run examples/01_enums_match_result.rsluau

# Traits with default methods, generics, static dispatch
rsluau run examples/02_traits_generics.rsluau --time

# #[packed] BufferVec ECS loop + fused iterators
rsluau run examples/03_packed_ecs_and_iterators.rsluau --stats

# Deterministic RAII Drop cleanup (including on ? early returns)
rsluau run examples/04_raii_drop.rsluau

# Inspect the generated --!strict --!native Luau right in your terminal
rsluau inspect examples/03_packed_ecs_and_iterators.rsluau --annotate --stats
```

## CLI Commands

### Project commands

Run these from a new project to use its settings.

```bash
rsluau init my_game --template=roblox
cd my_game
rsluau check --all-modes
rsluau build -O3
rsluau watch
```

With no input path, the CLI looks for the nearest `rsluau.toml` in the working directory or its parents. You can also pass its path directly. Explicit source files and directories keep the standalone behavior.

| Command | Project default |
| --- | --- |
| `build` and `watch` | Read `src/` and write to `dist/`. Use `-o` to override the destination. |
| `check` | Check all source files under `src/`. |
| `run`, `inspect` and `bench` | Use `src/main.rsluau`. For projects without this file, pass a specific source file. |

The reader supports one setting per line in the generated `[project]` section. It reads `safety`, `opt_level` and `template`. The Roblox template enables Rojo naming. CLI options take priority, followed by file safety directives and project defaults. Restart `watch` after changing the manifest.

The `init` command checks for existing starter files before writing. Directory builds and watches keep AST and token dumps in separate `.ast.txt` and `.tokens.txt` files.

### `rsluau build <file|dir>`

Compiles a single `.rsluau` file or recursively compiles every `.rsluau` file inside a directory.

```bash
# Single file
rsluau build main.rsluau -o main.luau

# Whole folder -> dist/
rsluau build src/ -o dist/ -O2

# Compact output (strips comments and blank lines)
rsluau build main.rsluau --minify -o main.min.luau

# Roblox ModuleScript (`return { ... }` instead of calling `main()`)
rsluau build examples/05_roblox_combat_module.rsluau --module -o Combat.luau

# Full Rojo project build (`#![server]` -> .server.luau, `#![client]` -> .client.luau, `#![module]` -> .luau)
rsluau build src/ -o dist/ --rojo

# Inspect internal AST or lexer tokens
rsluau build main.rsluau --emit=ast
rsluau build main.rsluau --emit=tokens
```

Optimization levels:
- `-O0`: skips DCE, constant folding, and loop buffer hoisting.
- `-O1`: turns on constant folding, algebraic simplification, and dead-code elimination.
- `-O2` (default): adds scalar constant propagation and `BufferVec` loop hoisting.
- `-O3` opts into range specialization. For integer ranges with constant bounds that fit in `i32`, the compiler can fold leading `skip` and `take` calls into the loop limits. A leading divisibility check such as `.filter(|x| x % 4 == 0)` can become a loop with step 4. Remaining stages keep their original order.

A pure range ending in `count()` or `sum()` can become a constant. The sum optimization requires a bound on every partial sum within Luau's exact integer range. Dynamic bounds and unsupported predicates keep the ordinary fused loop. The Luau header stays at `--!optimize 2`.

```bash
rsluau build examples/03_packed_ecs_and_iterators.rsluau -O3 --stats -o dist/particles.luau
```

The `specialized_ranges` counter reports how many iterator pipelines used these optimizations. `--opt-level=3` is equivalent to `-O3`. The default and `--release` still select `-O2`.

### `rsluau run <file>`

Compiles to a temporary `.luau` file and executes it with `luau --codegen` by default.

```bash
rsluau run main.rsluau --time --stats
rsluau run main.rsluau --vm   # run on the standard Luau VM instead of --codegen
```

### `rsluau check <file|dir>`

Runs the type checker and borrow checker without writing an output file. With `--all-modes`, every file is checked under easy, ergonomic and strict modes. The process returns exit code 1 if any check fails or the input directory is empty.

```bash
# Verify both rsluau and Luau's own strict type checker
rsluau check examples/03_packed_ecs_and_iterators.rsluau --luau-analyze

# Test one file against all three safety modes at once
rsluau check examples/01_enums_match_result.rsluau --all-modes
```

### `rsluau inspect <file>`

Prints syntax-highlighted Luau to stdout without creating files. Pass `--annotate` to include comments showing packed struct layouts, monomorphized specializations, hoisted loops, and fused iterators.

```bash
rsluau inspect examples/03_packed_ecs_and_iterators.rsluau --annotate
rsluau inspect examples/03_packed_ecs_and_iterators.rsluau --no-color > out.luau
```

### `rsluau watch <file|dir>`

Watches files for changes and automatically rebuilds (and optionally re-runs or checks with `luau-analyze`):

```bash
rsluau watch examples/03_packed_ecs_and_iterators.rsluau --run
rsluau watch src/ -o dist/ --rojo --luau-analyze
```

Directory builds preserve the source layout, so `src/a/main.rsluau` and `src/b/main.rsluau` produce separate files. With `--rojo`, client and server files get the same suffixes as in `build`. For a single input, use a trailing slash to create an output directory.

The watcher polls modification times and sizes every 350 ms. It also tracks the module paths considered for each entry, including missing files and higher-priority alternatives. A failed build or deleted source leaves the last successful output in place.

### `rsluau bench <file>`

Times repeated runs under `luau --codegen` and optionally compares against the plain VM:

```bash
rsluau bench examples/03_packed_ecs_and_iterators.rsluau --runs=5 --compare-vm
```

### `rsluau repl`

Interactive playground for testing expressions and checking how they compile to Luau:

```bash
rsluau repl --safety=strict
```

Inside the REPL:
- `:safety <easy|ergonomic|strict>` switches safety mode mid-session.
- `:luau <expr>` prints the compiled Luau without running it.
- `:explain <E0001..E0027>` prints a detailed guide for any error code.
- `:clear` resets session bindings, and `:quit` exits.

### `rsluau explain [CODE|--list]`

```bash
rsluau explain --list
rsluau explain E0021
```

### `rsluau init <dir>`

Scaffolds a starter project with `rsluau.toml` (`--template=cli`, `roblox`, or `ecs`):

```bash
rsluau init my_game --template=roblox
rsluau init particles --template=ecs
```

## Safety Modes

Set the safety mode either with a top-of-file directive or via `--safety=...` on the CLI (CLI overrides the file directive):

```rust
#![safety(easy)]      // static types, let/mut, Option/Result/?, exhaustive match
#![safety(ergonomic)] // default: adds ownership & use-after-move checks (E0020)
#![safety(strict)]    // adds &T / &mut T borrow checker with NLL (E0021..E0027)
```

## Iterator steps and loops

`step_by(n)` takes the first item, then every nth item. The step must be a positive integer. The compiler rejects invalid literals and checks dynamic steps once at runtime.

```rust
fn main() {
    let total = (1..=10).step_by(3).sum();
    println!("{}", total);
    let xs = vec![2, 4, 6, 8, 10, 12];
    for (idx, value) in xs.iter().step_by(2).enumerate() {
        println!("{} {}", idx, value);
    }
}
```

The sum is 22. The loop visits 2, 6 and 10 at indices 0, 1 and 2. Keep the chain together in a loop or finish it with a consumer such as `sum()`, `count()` or `collect()`. Storing an unfinished adapter chain in a local variable is unsupported.

## Fast Contiguous Memory with `#[packed]` and `BufferVec<T>`

Mark plain numeric/bool structs with `#[packed]` to store them directly inside a Luau `buffer`:

```rust
#[packed]
#[derive(Copy, Clone)]
struct Particle {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    active: u8,
}

fn step(particles: &mut BufferVec<Particle>, dt: f32) {
    for i in 0..particles.len() {
        if particles[i].active == 1 {
            particles[i].x += particles[i].vx * dt;
            particles[i].y += particles[i].vy * dt;
        }
    }
}
```

At `-O2`, `rsluau` hoists `particles.buf` before the loop and calculates `i * stride` once per iteration, emitting direct `buffer.readf32` / `buffer.writef32` calls.

## Roblox Studio Interop & Async

Put `#![module]`, `#![server]`, or `#![client]` along with `use roblox::*;` at the top of a file to call Roblox services, math types (`Vector2`, `Vector3`, `CFrame`, `Color3`, `UDim2`), GUI classes (`Frame`, `TextLabel`, `TextButton`, `ScrollingFrame`), signals, and `DataStore` directly:

```rust
#![server]
#![safety(strict)]

use roblox::*;

async fn load_profile(user_id: i64) -> Result<String, String> {
    let store = DATASTORE_SERVICE.GetDataStore("PlayerData");
    let key = format!("u_{}", user_id);
    let saved = try_pcall!(store.GetAsync(key))?;
    match saved {
        Some(data) => Ok(data),
        None => Ok("{}"),
    }
}
```

- `async fn` and `.await` compile onto Luau's stackful coroutines (zero state-machine bloat); `spawn!(expr)` launches concurrent work and returns a `TaskHandle<T>` you can `.await`.
- `pcall_result(|| ...)` and `try_pcall!(...)` wrap Luau `pcall` into `Result<T, String>` so DataStore/HTTP failures work naturally with `?`.
- Wrap `RBXScriptConnection` in a struct implementing `Drop` so leaving a scope or returning early via `?` calls `:Disconnect()` automatically.
- Build an entire Rojo tree with `rsluau build src/ -o dist/ --rojo` (or scaffold one with `rsluau init my_game --template=roblox`). See `examples/06_roblox_ui_kit.rsluau` and `examples/07_roblox_async_datastore.rsluau`.

Choose one script kind per file. Error `E0010` flags calls and properties used on the wrong side of a typed Roblox script.

| Client only | Server only |
| --- | --- |
| `RemoteEvent.FireServer`, `RemoteEvent.OnClientEvent` | `RemoteEvent.FireClient`, `RemoteEvent.FireAllClients`, `RemoteEvent.OnServerEvent` |
| `Players.LocalPlayer` | `DataStoreService.GetDataStore`, `DataStore.GetAsync`, `SetAsync`, `RemoveAsync` |

Modules and files without an explicit side can run in either context. The checker skips this rule for them.

## Optional language server

Build the separate editor package with Rust 1.85 or later. Its dependencies are isolated from the compiler package.

```bash
cargo build --locked --release --manifest-path editors/lsp/Cargo.toml
cargo test --locked --manifest-path editors/lsp/Cargo.toml
```

Point a standard LSP client at `editors/lsp/target/release/rsluau-lsp` (add `.exe` on Windows). Use stdio transport and associate `*.rsluau` files with the language ID `rsluau`.

The server accepts incremental UTF-16 edits, including CRLF line endings. It applies each batch in order, rejects stale versions and rechecks the whole document after a successful batch. Find References lists direct calls to top-level functions in the current file and skips ambiguous names. Completion, hover, go-to-definition and the document outline use top-level names in the active file. Navigation matches names and can be ambiguous when a local binding shadows a declaration. Imported modules are read from disk. Save dependency changes before editing the entry file. A VS Code client extension is not bundled.

## Running Tests and Benchmarks

```bash
cargo test
bash benchmarks/run_benchmarks.sh
```

Runtime tests compare Luau VM and native output after running `luau-analyze`. Selected regression cases run at all four optimization levels. Other tests check diagnostics, generated code and file changes through the watch CLI.
