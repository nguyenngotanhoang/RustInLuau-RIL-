use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::diagnostic::{all_error_codes, explain_code};
use crate::expand::ScriptKind;
use crate::optimize::OptLevel;
use crate::span::SafetyMode;
use crate::{compile_source, CompileOptions, CompileOutput, EmitKind};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
struct CommonFlags {
    opts: CompileOptions,
    output: Option<PathBuf>,
    use_codegen: bool,
    luau_analyze: bool,
    all_modes: bool,
    show_stats: bool,
    show_time: bool,
    run_on_watch: bool,
    rojo_naming: bool,
    compare_vm: bool,
    bench_runs: usize,
    template: String,
    color: bool,
    positional: Vec<String>,
}

impl Default for CommonFlags {
    fn default() -> Self {
        let color = env::var("NO_COLOR").is_err();
        Self {
            opts: CompileOptions::default(),
            output: None,
            use_codegen: true, // default fast native codegen!
            luau_analyze: false,
            all_modes: false,
            show_stats: false,
            show_time: false,
            run_on_watch: false,
            rojo_naming: false,
            compare_vm: false,
            bench_runs: 5,
            template: "cli".to_string(),
            color,
            positional: Vec::new(),
        }
    }
}

pub fn run_cli(args: &[String]) {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_main_help();
        return;
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        println!("rsluau {} (RustInLuau Compiler -> --!strict --!native Luau)", VERSION);
        return;
    }

    let cmd = args[0].as_str();
    let rest = &args[1..];
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        print_cmd_help(cmd);
        return;
    }

    let flags = parse_flags(rest);

    match cmd {
        "build" => cmd_build(&flags),
        "run" => cmd_run(&flags),
        "check" => cmd_check(&flags),
        "inspect" => cmd_inspect(&flags),
        "watch" => cmd_watch(&flags),
        "bench" => cmd_bench(&flags),
        "repl" => cmd_repl(&flags),
        "explain" => cmd_explain(&flags),
        "init" => cmd_init(&flags),
        other => {
            eprintln!("error: unknown subcommand `{}`\n", other);
            print_main_help();
            process::exit(1);
        }
    }
}

fn parse_flags(args: &[String]) -> CommonFlags {
    let mut f = CommonFlags::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-o" || a == "--out" {
            if let Some(p) = args.get(i + 1) {
                f.output = Some(PathBuf::from(p));
                i += 2;
                continue;
            }
            fatal("missing path after `-o`");
        } else if let Some(val) = a.strip_prefix("--safety=") {
            match SafetyMode::parse(val) {
                Some(m) => f.opts.force_safety = Some(m),
                None => fatal(&format!(
                    "invalid safety mode `{}` (expected: easy, ergonomic, strict)",
                    val
                )),
            }
        } else if a == "-O0" {
            f.opts.opt_level = OptLevel::O0;
        } else if a == "-O1" {
            f.opts.opt_level = OptLevel::O1;
        } else if a == "-O2" || a == "--release" {
            f.opts.opt_level = OptLevel::O2;
        } else if a == "-O3" {
            f.opts.opt_level = OptLevel::O3;
        } else if let Some(val) = a.strip_prefix("--opt-level=") {
            match OptLevel::parse(val) {
                Some(lv) => f.opts.opt_level = lv,
                None => fatal(&format!("invalid opt-level `{}` (expected: 0, 1, 2, 3)", val)),
            }
        } else if let Some(val) = a.strip_prefix("--emit=") {
            match EmitKind::parse(val) {
                Some(ek) => f.opts.emit = ek,
                None => fatal(&format!(
                    "invalid emit target `{}` (expected: luau, ast, tokens)",
                    val
                )),
            }
        } else if let Some(val) = a.strip_prefix("--runs=") {
            match val.parse::<usize>() {
                Ok(n) if n > 0 => f.bench_runs = n,
                _ => fatal(&format!("invalid `--runs` value `{}`", val)),
            }
        } else if let Some(val) = a.strip_prefix("--template=") {
            f.template = val.to_ascii_lowercase();
        } else if a == "--annotate" {
            f.opts.annotate = true;
        } else if a == "--minify" {
            f.opts.minify = true;
        } else if a == "--module" {
            f.opts.force_module = true;
        } else if a == "--no-native" {
            f.opts.no_native = true;
        } else if a == "--codegen" {
            f.use_codegen = true;
        } else if a == "--vm" {
            f.use_codegen = false;
        } else if a == "--luau-analyze" {
            f.luau_analyze = true;
        } else if a == "--all-modes" {
            f.all_modes = true;
        } else if a == "--stats" {
            f.show_stats = true;
        } else if a == "--time" {
            f.show_time = true;
        } else if a == "--run" {
            f.run_on_watch = true;
        } else if a == "--rojo" {
            f.rojo_naming = true;
        } else if a == "--compare-vm" {
            f.compare_vm = true;
        } else if a == "--no-color" {
            f.color = false;
        } else if a == "--list" {
            f.positional.push("--list".to_string());
        } else if !a.starts_with('-') {
            f.positional.push(a.to_string());
        } else {
            fatal(&format!("unknown option `{}` (run `rsluau --help`)", a));
        }
        i += 1;
    }
    f
}

// ==================== SUBCOMMANDS ====================

fn write_output(source: &Path, dest: &Path, res: &CompileOutput) -> std::io::Result<()> {
    if let Ok(output) = dest.canonicalize() {
        if std::iter::once(source)
            .chain(res.sources.module_paths.iter().map(PathBuf::as_path))
            .any(|p| p.canonicalize().ok().as_ref() == Some(&output))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to overwrite input",
            ));
        }
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(dest, &res.luau_code)
}

fn cmd_build(f: &CommonFlags) {
    let target = require_input(f, "build");
    let path = PathBuf::from(&target);

    if path.is_dir() {
        let files = collect_rsluau_files(&path);
        if files.is_empty() {
            fatal(&format!("no `.rsluau` files found in `{}`", path.display()));
        }
        let out_dir = f.output.clone().unwrap_or_else(|| path.join("dist"));
        let mut ok_count = 0usize;
        let mut err_count = 0usize;
        let t_all = Instant::now();

        for file in &files {
            let rel = file.strip_prefix(&path).unwrap_or(file);
            match compile_file(file, &f.opts) {
                Ok(res) => {
                    if !res.diagnostics.items.is_empty() {
                        eprint!("{}", res.diagnostics.render_all(&res.sources, f.color));
                    }
                    if res.diagnostics.has_errors() {
                        err_count += 1;
                    } else {
                        let out_file = rojo_output_path(&out_dir.join(rel), res.script_kind, f.rojo_naming);
                        if let Err(e) = write_output(file, &out_file, &res) {
                            eprintln!("failed writing `{}`: {}", out_file.display(), e);
                            err_count += 1;
                        } else {
                            ok_count += 1;
                            println!(
                                "{} {} -> {} ({:.1} ms)",
                                paint(f.color, "1;32", "  Built"),
                                rel.display(),
                                out_file.display(),
                                res.compile_ms
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!("error reading `{}`: {}", file.display(), e);
                    err_count += 1;
                }
            }
        }
        println!(
            "\n{} {}/{} file(s) compiled in {:.1} ms",
            paint(f.color, "1;36", "Summary:"),
            ok_count,
            ok_count + err_count,
            t_all.elapsed().as_secs_f64() * 1000.0
        );
        if err_count > 0 {
            process::exit(1);
        }
        return;
    }

    let res = compile_file_or_exit(&path, &f.opts, f.color);
    let out_path = f.output.clone().unwrap_or_else(|| match f.opts.emit {
        EmitKind::Luau => rojo_output_path(&path, res.script_kind, f.rojo_naming),
        EmitKind::Ast => path.with_extension("ast.txt"),
        EmitKind::Tokens => path.with_extension("tokens.txt"),
    });
    if let Err(e) = write_output(&path, &out_path, &res) {
        fatal(&format!("failed to write `{}`: {}", out_path.display(), e));
    }
    if f.show_stats {
        print_stats(&res, f.color);
    }
    eprintln!(
        "{} {} -> {} (safety={}, -O{}, {:.2} ms, {} bytes)",
        paint(f.color, "1;32", "Compiled"),
        path.display(),
        out_path.display(),
        res.safety_used,
        res.opt_level.as_num(),
        res.compile_ms,
        res.luau_code.len()
    );
}

fn cmd_run(f: &CommonFlags) {
    let target = require_input(f, "run");
    let path = PathBuf::from(&target);
    let res = compile_file_or_exit(&path, &f.opts, f.color);
    if f.show_stats {
        print_stats(&res, f.color);
    }

    let tmp = temp_luau_path("run");
    if let Err(e) = fs::write(&tmp, &res.luau_code) {
        fatal(&format!("failed writing temp file: {}", e));
    }
    let t_run = Instant::now();
    let mut cmd = Command::new(find_luau_tool("luau"));
    if f.use_codegen {
        cmd.arg("--codegen");
    }
    cmd.arg(&tmp);
    let status = cmd.status();
    let run_ms = t_run.elapsed().as_secs_f64() * 1000.0;
    let _ = fs::remove_file(&tmp);

    if f.show_time {
        let mode = if f.use_codegen { "luau --codegen" } else { "luau VM" };
        eprintln!(
            "{} compile={:.2} ms | exec ({})={:.2} ms",
            paint(f.color, "1;36", "[time]"),
            res.compile_ms,
            mode,
            run_ms
        );
    }

    match status {
        Ok(st) if st.success() => {}
        Ok(st) => process::exit(st.code().unwrap_or(1)),
        Err(e) => fatal(&format!("failed to invoke `luau`: {}", e)),
    }
}

fn cmd_check(f: &CommonFlags) {
    let target = require_input(f, "check");
    let path = PathBuf::from(&target);

    if f.all_modes {
        let src = fs::read_to_string(&path).unwrap_or_else(|e| fatal(&e.to_string()));
        println!(
            "{} {}",
            paint(f.color, "1;36", "Safety Matrix for"),
            path.display()
        );
        for mode in [SafetyMode::Easy, SafetyMode::Ergonomic, SafetyMode::Strict] {
            let mut mopts = f.opts.clone();
            mopts.force_safety = Some(mode);
            let res = compile_source(&path.display().to_string(), &src, path.parent(), &mopts);
            if res.diagnostics.has_errors() {
                let codes: Vec<&str> = res
                    .diagnostics
                    .items
                    .iter()
                    .filter_map(|d| d.code)
                    .collect();
                println!(
                    "  {:<10} : {} ({} error(s): {})",
                    mode.as_str(),
                    paint(f.color, "1;31", "FAIL"),
                    res.diagnostics.error_count(),
                    codes.join(", ")
                );
            } else {
                println!(
                    "  {:<10} : {} ({:.2} ms)",
                    mode.as_str(),
                    paint(f.color, "1;32", "PASS"),
                    res.compile_ms
                );
            }
        }
        return;
    }

    let files = if path.is_dir() {
        collect_rsluau_files(&path)
    } else {
        vec![path]
    };
    let mut failed = 0usize;
    for file in &files {
        let res = match compile_file(file, &f.opts) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("error reading `{}`: {}", file.display(), e);
                failed += 1;
                continue;
            }
        };
        if !res.diagnostics.items.is_empty() {
            eprint!("{}", res.diagnostics.render_all(&res.sources, f.color));
        }
        if res.diagnostics.has_errors() {
            failed += 1;
            continue;
        }
        if f.show_stats {
            print_stats(&res, f.color);
        }
        if f.luau_analyze {
            let tmp = temp_luau_path("analyze");
            let _ = fs::write(&tmp, &res.luau_code);
            let out = Command::new(find_luau_tool("luau-analyze")).arg(&tmp).output();
            let _ = fs::remove_file(&tmp);
            match out {
                Ok(o) if o.status.success() => {
                    let warns = String::from_utf8_lossy(&o.stdout);
                    let w_trim = warns.trim();
                    if !w_trim.is_empty() {
                        eprintln!("{}", w_trim);
                    }
                    println!(
                        "{} {} (rsluau + luau-analyze, safety={}, {:.2} ms)",
                        paint(f.color, "1;32", "OK"),
                        file.display(),
                        res.safety_used,
                        res.compile_ms
                    );
                }
                Ok(o) => {
                    eprint!("{}", String::from_utf8_lossy(&o.stdout));
                    eprint!("{}", String::from_utf8_lossy(&o.stderr));
                    failed += 1;
                }
                Err(e) => fatal(&format!("failed to invoke `luau-analyze`: {}", e)),
            }
        } else {
            println!(
                "{} {} (safety={}, -O{}, {:.2} ms)",
                paint(f.color, "1;32", "OK"),
                file.display(),
                res.safety_used,
                res.opt_level.as_num(),
                res.compile_ms
            );
        }
    }
    if failed > 0 {
        process::exit(1);
    }
}

fn cmd_inspect(f: &CommonFlags) {
    let target = require_input(f, "inspect");
    let path = PathBuf::from(&target);
    let res = compile_file_or_exit(&path, &f.opts, f.color);

    if f.color && f.opts.emit == EmitKind::Luau {
        print_highlighted_luau(&res.luau_code);
    } else {
        print!("{}", res.luau_code);
    }
    if f.show_stats || f.opts.annotate {
        print_stats(&res, f.color);
    }
}

type WatchStamp = Option<(SystemTime, u64)>;

fn watch_stamp(path: &Path) -> WatchStamp {
    let meta = fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn watch_tool(tool: &str, codegen: bool, code: &str) {
    let tmp = temp_luau_path("watch");
    if let Err(e) = fs::write(&tmp, code) {
        eprintln!("failed writing `{}`: {}", tmp.display(), e);
        return;
    }
    let mut cmd = Command::new(find_luau_tool(tool));
    if codegen {
        cmd.arg("--codegen");
    }
    let status = cmd.arg(&tmp).status();
    let _ = fs::remove_file(&tmp);
    match status {
        Ok(st) if st.success() => {}
        Ok(st) => eprintln!("`{}` failed: {}", tool, st),
        Err(e) => eprintln!("failed to invoke `{}`: {}", tool, e),
    }
}

fn cmd_watch(f: &CommonFlags) {
    let target = require_input(f, "watch");
    let path = PathBuf::from(&target);
    println!(
        "{} {} (Ctrl+C to stop)",
        paint(f.color, "1;36", "Watching"),
        path.display()
    );

    let directory = path.is_dir();
    let output_is_dir = directory
        || f.output.as_ref().is_some_and(|out| {
            out.is_dir() || out.to_string_lossy().ends_with(std::path::is_separator)
        });
    let mut inputs = HashMap::<PathBuf, Vec<(PathBuf, WatchStamp)>>::new();
    loop {
        let files = if directory {
            collect_rsluau_files(&path)
        } else {
            vec![path.clone()]
        };
        inputs.retain(|file, _| files.binary_search(file).is_ok());
        for file in files {
            let watched = inputs.entry(file.clone()).or_default();
            if !watched.is_empty() && watched.iter().all(|(p, stamp)| watch_stamp(p) == *stamp) {
                continue;
            }
            watched.clear();
            watched.push((file.clone(), watch_stamp(&file)));
            println!(
                "\n{} {}",
                paint(f.color, "1;33", "[change]"),
                file.display()
            );
            let res = match compile_file(&file, &f.opts) {
                Ok(res) => res,
                Err(e) => {
                    eprintln!("error reading `{}`: {}", file.display(), e);
                    continue;
                }
            };
            for module in &res.sources.module_paths {
                watched.push((module.clone(), watch_stamp(module)));
            }
            if !res.diagnostics.items.is_empty() {
                eprint!("{}", res.diagnostics.render_all(&res.sources, f.color));
            }
            if res.diagnostics.has_errors() {
                continue;
            }
            if let Some(out) = &f.output {
                let dest = if output_is_dir {
                    let rel = if directory {
                        file.strip_prefix(&path).unwrap_or(&file)
                    } else {
                        file.file_name().map(Path::new).unwrap_or(&file)
                    };
                    rojo_output_path(&out.join(rel), res.script_kind, f.rojo_naming)
                } else {
                    out.clone()
                };
                if let Err(e) = write_output(&file, &dest, &res) {
                    eprintln!("failed writing `{}`: {}", dest.display(), e);
                    continue;
                }
                println!(
                    "{} -> {} ({:.2} ms)",
                    paint(f.color, "1;32", "Built"),
                    dest.display(),
                    res.compile_ms
                );
            }
            if f.luau_analyze {
                watch_tool("luau-analyze", false, &res.luau_code);
            }
            if f.run_on_watch {
                watch_tool("luau", f.use_codegen, &res.luau_code);
            }
        }

        thread::sleep(Duration::from_millis(350));
    }
}

fn cmd_bench(f: &CommonFlags) {
    let target = require_input(f, "bench");
    let path = PathBuf::from(&target);
    let res = compile_file_or_exit(&path, &f.opts, f.color);
    let tmp = temp_luau_path("bench");
    if let Err(e) = fs::write(&tmp, &res.luau_code) {
        fatal(&format!("failed writing bench temp file: {}", e));
    }

    println!(
        "{} {} ({} run(s), safety={}, -O{}, compile={:.2} ms)",
        paint(f.color, "1;36", "Benchmarking"),
        path.display(),
        f.bench_runs,
        res.safety_used,
        res.opt_level.as_num(),
        res.compile_ms
    );

    let (cg_min, cg_avg, cg_max) = run_timed_luau(&tmp, true, f.bench_runs);
    println!(
        "  {:<16} min={:7.2} ms | avg={:7.2} ms | max={:7.2} ms",
        paint(f.color, "1;32", "luau --codegen"),
        cg_min,
        cg_avg,
        cg_max
    );

    if f.compare_vm {
        let (vm_min, vm_avg, vm_max) = run_timed_luau(&tmp, false, f.bench_runs);
        println!(
            "  {:<16} min={:7.2} ms | avg={:7.2} ms | max={:7.2} ms",
            paint(f.color, "1;33", "luau VM"),
            vm_min,
            vm_avg,
            vm_max
        );
        if cg_avg > 0.0 {
            println!(
                "  {} {:.2}x faster with --codegen",
                paint(f.color, "1;36", "Speedup:"),
                vm_avg / cg_avg
            );
        }
    }

    let _ = fs::remove_file(&tmp);
}

fn run_timed_luau(path: &Path, codegen: bool, runs: usize) -> (f64, f64, f64) {
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t0 = Instant::now();
        let mut cmd = Command::new(find_luau_tool("luau"));
        if codegen {
            cmd.arg("--codegen");
        }
        let out = cmd.arg(path).output().unwrap_or_else(|e| fatal(&e.to_string()));
        if !out.status.success() {
            eprint!("{}", String::from_utf8_lossy(&out.stderr));
            process::exit(1);
        }
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let min = times.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = times.iter().cloned().fold(0.0_f64, f64::max);
    let avg = times.iter().sum::<f64>() / (times.len().max(1) as f64);
    (min, avg, max)
}

fn cmd_repl(f: &CommonFlags) {
    let mut safety = f.opts.force_safety.unwrap_or(SafetyMode::Ergonomic);
    let mut history_stmts: Vec<String> = Vec::new();
    let mut top_items: Vec<String> = Vec::new();

    println!(
        "{} v{} — Interactive Rust-in-Luau REPL (safety={})",
        paint(f.color, "1;36", "rsluau"),
        VERSION,
        safety
    );
    println!("Type Rust statements/expressions, or `:help`, `:luau <expr>`, `:safety <mode>`, `:explain <CODE>`, `:clear`, `:quit`.\n");

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    loop {
        print!("{} ", paint(f.color, "1;32", &format!("rsluau({})>", safety)));
        let _ = stdout.flush();

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches!(trimmed, ":q" | ":quit" | ":exit") {
            break;
        }
        if trimmed == ":help" {
            println!(
                "Commands:\n  \
                 :safety <easy|ergonomic|strict>  Switch safety mode\n  \
                 :luau <expr/stmt>                Show compiled Luau without running\n  \
                 :explain <E0001..E0027>          Explain a compiler error code\n  \
                 :clear                           Reset session variables & items\n  \
                 :quit                            Exit REPL"
            );
            continue;
        }
        if trimmed == ":clear" {
            history_stmts.clear();
            top_items.clear();
            println!("Session cleared.");
            continue;
        }
        if let Some(mode_str) = trimmed.strip_prefix(":safety ") {
            match SafetyMode::parse(mode_str.trim()) {
                Some(m) => {
                    safety = m;
                    println!("Safety mode set to `{}`.", safety);
                }
                None => println!("Unknown mode `{}`. Use: easy, ergonomic, strict.", mode_str.trim()),
            }
            continue;
        }
        if let Some(code) = trimmed.strip_prefix(":explain ") {
            if let Some(text) = explain_code(code.trim()) {
                println!("{}", text);
            } else {
                println!("Unknown error code `{}`.", code.trim());
            }
            continue;
        }

        let (inspect_only, snippet) = if let Some(s) = trimmed.strip_prefix(":luau ") {
            (true, s.trim())
        } else {
            (false, trimmed)
        };

        let is_top_item = snippet.starts_with("struct ")
            || snippet.starts_with("enum ")
            || snippet.starts_with("fn ")
            || snippet.starts_with("trait ")
            || snippet.starts_with("impl ")
            || snippet.starts_with("#[");

        let is_let_or_stmt = snippet.starts_with("let ") || snippet.ends_with(';');

        let mut src = String::new();
        for item in &top_items {
            src.push_str(item);
            src.push('\n');
        }
        if is_top_item {
            src.push_str(snippet);
            src.push('\n');
            src.push_str("fn main() {}\n");
        } else {
            src.push_str("fn main() {\n");
            for st in &history_stmts {
                src.push_str("    ");
                src.push_str(st);
                src.push('\n');
            }
            if is_let_or_stmt {
                src.push_str("    ");
                src.push_str(snippet);
                if !snippet.ends_with(';') {
                    src.push(';');
                }
                src.push('\n');
            } else if snippet.starts_with("println!") || snippet.starts_with("print!") {
                src.push_str("    ");
                src.push_str(snippet);
                src.push_str(";\n");
            } else {
                src.push_str(&format!("    let _repl_val = {};\n    println!(\"=> {{:?}}\", _repl_val);\n", snippet));
            }
            src.push_str("}\n");
        }

        let opts = CompileOptions {
            force_safety: Some(safety),
            opt_level: f.opts.opt_level,
            ..Default::default()
        };
        let res = compile_source("<repl>", &src, None, &opts);
        if res.diagnostics.has_errors() {
            eprint!("{}", res.diagnostics.render_all(&res.sources, f.color));
            continue;
        }

        if inspect_only {
            if f.color {
                print_highlighted_luau(&res.luau_code);
            } else {
                print!("{}", res.luau_code);
            }
            continue;
        }

        if is_top_item {
            top_items.push(snippet.to_string());
            println!("defined.");
            continue;
        }

        // Execute snippet via `luau`
        let tmp = temp_luau_path("repl");
        if fs::write(&tmp, &res.luau_code).is_ok() {
            let out = Command::new(find_luau_tool("luau"))
                .arg("--codegen")
                .arg(&tmp)
                .output();
            let _ = fs::remove_file(&tmp);
            match out {
                Ok(o) if o.status.success() => {
                    let s = String::from_utf8_lossy(&o.stdout);
                    // Only print new lines produced by the latest snippet
                    if !s.is_empty() {
                        print!("{}", s);
                    }
                    if is_let_or_stmt && !snippet.starts_with("println!") {
                        let mut saved = snippet.to_string();
                        if !saved.ends_with(';') {
                            saved.push(';');
                        }
                        history_stmts.push(saved);
                    }
                }
                Ok(o) => eprint!("{}", String::from_utf8_lossy(&o.stderr)),
                Err(e) => eprintln!("failed to run `luau`: {}", e),
            }
        }
    }
}

fn cmd_explain(f: &CommonFlags) {
    let arg = f.positional.first().map(|s| s.as_str()).unwrap_or("--list");
    if arg == "--list" {
        println!("{}\n", paint(f.color, "1;36", "RustInLuau Error Codes:"));
        for (code, cat, desc) in all_error_codes() {
            println!(
                "  {}  [{:<9}]  {}",
                paint(f.color, "1;33", code),
                cat,
                desc
            );
        }
        println!("\nRun `rsluau explain <CODE>` for examples and fixes.");
        return;
    }
    if let Some(text) = explain_code(arg) {
        println!("{}", text);
    } else {
        fatal(&format!("unknown error code `{}` (run `rsluau explain --list`)", arg));
    }
}

fn cmd_init(f: &CommonFlags) {
    let dir = PathBuf::from(
        f.positional
            .first()
            .map(|s| s.as_str())
            .unwrap_or("my_rsluau_app"),
    );
    let src_dir = dir.join("src");
    if let Err(e) = fs::create_dir_all(&src_dir) {
        fatal(&format!("failed creating `{}`: {}", src_dir.display(), e));
    }

    let manifest = format!(
        "[project]\nname = \"{}\"\nversion = \"0.1.0\"\nsafety = \"ergonomic\"\nopt_level = 2\ntemplate = \"{}\"\n",
        dir.file_name().and_then(|s| s.to_str()).unwrap_or("app"),
        f.template
    );
    let _ = fs::write(dir.join("rsluau.toml"), manifest);

    let (main_file, starter) = match f.template.as_str() {
        "roblox" => {
            let rojo = r#"{
  "name": "rsluau-roblox-game",
  "tree": {
    "$className": "DataModel",
    "ReplicatedStorage": {
      "Shared": {
        "$path": "dist/shared"
      }
    },
    "ServerScriptService": {
      "Server": {
        "$path": "dist/server"
      }
    },
    "StarterPlayer": {
      "StarterPlayerScripts": {
        "Client": {
          "$path": "dist/client"
        }
      }
    }
  }
}
"#;
            let _ = fs::write(dir.join("default.project.json"), rojo);
            let _ = fs::create_dir_all(src_dir.join("shared"));
            let _ = fs::create_dir_all(src_dir.join("server"));
            let _ = fs::create_dir_all(src_dir.join("client"));

            let server_src = r#"#![server]
#![safety(strict)]

use roblox::*;

async fn load_profile(user_id: i64) -> Result<String, String> {
    let store = DATASTORE_SERVICE.GetDataStore("PlayerProfiles");
    let key = format!("player_{}", user_id);
    let saved = try_pcall!(store.GetAsync(key))?;
    match saved {
        Some(data) => Ok(data),
        None => Ok("{\"coins\": 100}"),
    }
}

async fn main() {
    for p in PLAYERS.GetPlayers().iter() {
        match load_profile(p.UserId).await {
            Ok(data) => println!("Loaded {}: {}", p.Name, data),
            Err(e) => println!("DataStore error for {}: {}", p.Name, e),
        }
    }
}
"#;
            let client_src = r#"#![client]
#![safety(strict)]

use roblox::*;

struct ConnectionGuard {
    conn: RBXScriptConnection,
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if self.conn.Connected {
            self.conn.Disconnect();
        }
    }
}

fn main() {
    let _guard = ConnectionGuard {
        conn: RUN_SERVICE.Heartbeat.Connect(|| {}),
    };
    println!("HUD Client initialized");
}
"#;
            let _ = fs::write(src_dir.join("server/GameServer.rsluau"), server_src);
            let _ = fs::write(src_dir.join("client/HudController.rsluau"), client_src);
            (
                src_dir.join("shared/Combat.rsluau"),
                r#"#![module]
#![safety(strict)]

use roblox::*;

pub fn compute_damage(origin: Vector3, target: Vector3, base: f64) -> f64 {
    let dist = (target - origin).Magnitude;
    if dist < 15.0 { base * 2.0 } else { base }
}
"#,
            )
        }
        "ecs" => (
            src_dir.join("main.rsluau"),
            r#"#![safety(strict)]

#[packed]
#[derive(Copy, Clone)]
struct Entity {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    alive: u8,
}

fn main() {
    let mut world: BufferVec<Entity> = BufferVec::with_capacity(1024);
    for i in 0..1024 {
        world.push(Entity { x: i as f32, y: 0.0, vx: 1.5, vy: -0.5, alive: 1 });
    }
    for i in 0..world.len() {
        if world[i].alive == 1 {
            world[i].x += world[i].vx * 0.016;
            world[i].y += world[i].vy * 0.016;
        }
    }
    println!("Updated {} packed entities: e[0]=({:.3}, {:.3})", world.len(), world[0].x, world[0].y);
}
"#,
        ),
        _ => (
            src_dir.join("main.rsluau"),
            r#"// Starter RustInLuau app — run: rsluau run src/main.rsluau --time
#![safety(ergonomic)]

#[derive(Debug, Clone, PartialEq)]
struct Player {
    name: String,
    hp: f64,
}

impl Player {
    fn new(name: String, hp: f64) -> Self {
        Self { name, hp }
    }
    fn take_damage(&mut self, dmg: f64) {
        self.hp = (self.hp - dmg).max(0.0);
    }
}

fn main() {
    let mut hero = Player::new("Aria", 100.0);
    hero.take_damage(35.0);
    println!("Hero: {:?}", hero);

    let sum_sq: i32 = (1..=10).filter(|x| x % 2 == 0).map(|x| x * x).sum();
    println!("Even squares sum = {}", sum_sq);
}
"#,
        ),
    };

    if let Err(e) = fs::write(&main_file, starter) {
        fatal(&format!("failed writing `{}`: {}", main_file.display(), e));
    }
    println!(
        "{} `{}` project at {}",
        paint(f.color, "1;32", "Initialized"),
        f.template,
        dir.display()
    );
    if f.template == "roblox" {
        println!("  next: rsluau build {}/src -o {}/dist --rojo && rojo serve", dir.display(), dir.display());
    } else {
        println!("  next: rsluau run {}", main_file.display());
    }
}

fn rojo_output_path(base: &Path, kind: ScriptKind, rojo: bool) -> PathBuf {
    if !rojo {
        return base.with_extension("luau");
    }
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("init");
    let filename = match kind {
        ScriptKind::Server => format!("{}.server.luau", stem),
        ScriptKind::Client => format!("{}.client.luau", stem),
        ScriptKind::Module | ScriptKind::Default => format!("{}.luau", stem),
    };
    base.with_file_name(filename)
}

// ==================== HELPERS ====================

fn compile_file(path: &Path, opts: &CompileOptions) -> io::Result<CompileOutput> {
    let src = fs::read_to_string(path)?;
    Ok(compile_source(
        &path.display().to_string(),
        &src,
        path.parent(),
        opts,
    ))
}

fn compile_file_or_exit(path: &Path, opts: &CompileOptions, color: bool) -> CompileOutput {
    let res = match compile_file(path, opts) {
        Ok(r) => r,
        Err(e) => fatal(&format!("failed to read `{}`: {}", path.display(), e)),
    };
    if !res.diagnostics.items.is_empty() {
        eprint!("{}", res.diagnostics.render_all(&res.sources, color));
    }
    if res.diagnostics.has_errors() {
        eprintln!(
            "{} due to {} previous error(s) [safety={}]",
            paint(color, "1;31", "aborting"),
            res.diagnostics.error_count(),
            res.safety_used
        );
        process::exit(1);
    }
    res
}

fn print_stats(res: &CompileOutput, color: bool) {
    eprintln!(
        "{} safety={} | -O{} | {:.2}ms | folded={} | mono={} | fused_iters={} | specialized_ranges={} | hoisted_loops={} | dce_pruned={} | packed={}",
        paint(color, "1;36", "[rsluau]"),
        res.safety_used,
        res.opt_level.as_num(),
        res.compile_ms,
        res.stats.constants_folded,
        res.stats.generics_monomorphized,
        res.stats.iterators_fused,
        res.stats.ranges_specialized,
        res.stats.loops_hoisted,
        res.stats.dead_fns_eliminated,
        res.stats.packed_structs
    );
}

fn print_highlighted_luau(code: &str) {
    let kw = [
        "local", "function", "end", "if", "then", "elseif", "else", "for", "do", "while",
        "return", "break", "continue", "and", "or", "not", "true", "false", "nil", "export",
        "type",
    ];
    for (idx, line) in code.lines().enumerate() {
        let num = format!("\x1b[2;37m{:>4} |\x1b[0m ", idx + 1);
        let trimmed = line.trim_start();
        if trimmed.starts_with("--!") {
            println!("{}\x1b[1;35m{}\x1b[0m", num, line);
            continue;
        }
        if trimmed.starts_with("--") {
            println!("{}\x1b[2;32m{}\x1b[0m", num, line);
            continue;
        }
        let mut out = String::new();
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push_str("\x1b[33m");
                out.push_str(&line[start..i]);
                out.push_str("\x1b[0m");
            } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &line[start..i];
                if kw.contains(&word) {
                    out.push_str("\x1b[1;34m");
                    out.push_str(word);
                    out.push_str("\x1b[0m");
                } else {
                    out.push_str(word);
                }
            } else {
                let ch = line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        println!("{}{}", num, out);
    }
}

fn collect_rsluau_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if !matches!(name, "target" | ".git" | "dist") {
                    out.extend(collect_rsluau_files(&p));
                }
            } else if p.extension().and_then(|s| s.to_str()) == Some("rsluau") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn find_luau_tool(name: &str) -> String {
    if let Ok(home) = env::var("HOME") {
        let local = format!("{}/.local/bin/{}", home, name);
        if Path::new(&local).exists() {
            return local;
        }
    }
    name.to_string()
}

fn temp_luau_path(tag: &str) -> PathBuf {
    env::temp_dir().join(format!("rsluau_{}_{}.luau", tag, process::id()))
}

fn require_input(f: &CommonFlags, cmd: &str) -> String {
    f.positional
        .first()
        .cloned()
        .unwrap_or_else(|| fatal(&format!("missing input path for `rsluau {}`", cmd)))
}

fn paint(color: bool, ansi: &str, text: &str) -> String {
    if color {
        format!("\x1b[{}m{}\x1b[0m", ansi, text)
    } else {
        text.to_string()
    }
}

fn fatal(msg: &str) -> ! {
    eprintln!("\x1b[1;31merror:\x1b[0m {}", msg);
    process::exit(1);
}

fn print_main_help() {
    println!(
        "\x1b[1;36mRustInLuau (rsluau)\x1b[0m v{} — Rust-to-Luau (--!strict --!native) Compiler & Toolchain\n\n\
         \x1b[1mCOMMANDS:\x1b[0m\n  \
           build   <file|dir>   Compile .rsluau file(s) to clean --!strict --!native .luau\n  \
           run     <file>       Compile and execute via `luau --codegen` (or `--vm`)\n  \
           check   <file|dir>   Type & borrow check (supports `--all-modes` & `--luau-analyze`)\n  \
           inspect <file>       Print syntax-highlighted generated Luau directly to stdout\n  \
           watch   <file|dir>   Auto-rebuild (and optionally `--run`) on file changes\n  \
           bench   <file>       Benchmark compiled Luau (`--runs=N`, `--compare-vm`)\n  \
           repl                 Interactive Rust-in-Luau playground & learning REPL\n  \
           explain [CODE|--list] Explain compiler error codes (`E0001`..`E0027`)\n  \
           init    <dir>        Scaffold starter project (`--template=cli|roblox|ecs`)\n\n\
         \x1b[1mGLOBAL OPTIONS:\x1b[0m\n  \
           --safety=<easy|ergonomic|strict>  Progressive safety level (default: ergonomic)\n  \
           -O0 | -O1 | -O2 | -O3             Optimization level (default: -O2)\n  \
           --annotate                        Add learning comments in generated Luau\n  \
           --minify                          Strip comments/blank lines for compact output\n  \
           --module                          Emit Roblox ModuleScript (`return {{ ... }}`)\n  \
           --rojo                            Use Rojo filenames (.server.luau / .client.luau / .luau)\n  \
           --emit=<luau|ast|tokens>          Choose compiler output format\n  \
           --stats                           Print optimization & DCE metrics\n  \
           --no-color                        Disable ANSI color output\n\n\
         Run `rsluau <command> --help` for command-specific options.",
        VERSION
    );
}

fn print_cmd_help(cmd: &str) {
    match cmd {
        "build" => println!(
            "Usage: rsluau build <file|dir> [-o <out>] [OPTIONS]\n\
             Options: --safety=..., -O0|-O1|-O2|-O3, --module, --rojo, --annotate, --minify, --emit=luau|ast|tokens, --stats"
        ),
        "run" => println!(
            "Usage: rsluau run <file> [OPTIONS]\n\
             Options: --codegen (default), --vm, --time, --safety=..., -O0|-O1|-O2|-O3, --stats"
        ),
        "check" => println!(
            "Usage: rsluau check <file|dir> [OPTIONS]\n\
             Options: --safety=..., --all-modes, --luau-analyze, --stats"
        ),
        "inspect" => println!(
            "Usage: rsluau inspect <file> [OPTIONS]\n\
             Options: --safety=..., -O0|-O1|-O2|-O3, --annotate, --minify, --emit=luau|ast|tokens, --stats, --no-color"
        ),
        "watch" => println!(
            "Usage: rsluau watch <file|dir> [-o <out>] [OPTIONS]\n\
             Options: --run, --codegen|--vm, --luau-analyze, --rojo, --safety=..., -O0|-O1|-O2|-O3"
        ),
        "bench" => println!(
            "Usage: rsluau bench <file> [OPTIONS]\n\
             Options: --runs=N (default 5), --compare-vm, --safety=..., -O0|-O1|-O2|-O3"
        ),
        "repl" => println!(
            "Usage: rsluau repl [--safety=easy|ergonomic|strict]\n\
             Inside REPL: :help, :luau <expr>, :safety <mode>, :explain <CODE>, :clear, :quit"
        ),
        "explain" => println!("Usage: rsluau explain [E0001..E0027 | --list]"),
        "init" => println!("Usage: rsluau init <dir> [--template=cli|roblox|ecs]"),
        _ => print_main_help(),
    }
}
