use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use rsluau::optimize::OptLevel;
use rsluau::span::SafetyMode;
use rsluau::{compile_source, CompileOptions};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn luau_bin(name: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/user".into());
    let local = format!("{}/.local/bin/{}", home, name);
    if std::path::Path::new(&local).exists() {
        local
    } else {
        name.to_string()
    }
}

fn compile_analyze_and_run(src: &str, safety: SafetyMode) -> String {
    compile_analyze_and_run_inner(src, safety, true)
}

fn compile_analyze_and_run_vm(src: &str, safety: SafetyMode) -> String {
    compile_analyze_and_run_inner(src, safety, false)
}

fn compile_analyze_and_run_inner(src: &str, safety: SafetyMode, run_codegen: bool) -> String {
    compile_at_level(src, safety, run_codegen, OptLevel::O2)
}

fn compile_at_level(src: &str, safety: SafetyMode, run_codegen: bool, opt_level: OptLevel) -> String {
    let opts = CompileOptions {
        opt_level,
        force_safety: Some(safety),
        ..Default::default()
    };
    let out = compile_source("test.rsluau", src, None, &opts);
    if out.diagnostics.has_errors() {
        panic!(
            "Unexpected compile error(s):\n{}",
            out.diagnostics.render_all(&out.sources, false)
        );
    }

    let id = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let tmp_path = std::env::temp_dir().join(format!("rsluau_itest_{}_{}.luau", std::process::id(), id));
    fs::write(&tmp_path, &out.luau_code).expect("write temp luau");

    // 1. Verify luau-analyze produces 0 TypeErrors AND 0 Warnings (no FunctionUnused / LocalShadow!)
    let analyze = Command::new(luau_bin("luau-analyze"))
        .arg(&tmp_path)
        .output()
        .expect("run luau-analyze");
    let analyze_stdout = String::from_utf8_lossy(&analyze.stdout);
    let analyze_stderr = String::from_utf8_lossy(&analyze.stderr);
    if !analyze.status.success() || !analyze_stdout.trim().is_empty() || !analyze_stderr.trim().is_empty() {
        let _ = fs::remove_file(&tmp_path);
        panic!(
            "luau-analyze failed or emitted warnings!\n--- GENERATED LUAU ---\n{}\n--- ANALYZE OUTPUT ---\n{}{}",
            out.luau_code, analyze_stdout, analyze_stderr
        );
    }

    // 2. Run in standard Luau VM
    let vm = Command::new(luau_bin("luau"))
        .arg(&tmp_path)
        .output()
        .expect("run luau");
    assert!(
        vm.status.success(),
        "luau VM failed:\n{}\n--- LUAU ---\n{}",
        String::from_utf8_lossy(&vm.stderr),
        out.luau_code
    );
    let vm_out = String::from_utf8_lossy(&vm.stdout).to_string();

    if !run_codegen {
        let _ = fs::remove_file(&tmp_path);
        return vm_out;
    }

    // 3. Run in Luau native --codegen mode and assert identical stdout!
    let jit = Command::new(luau_bin("luau"))
        .arg("--codegen")
        .arg(&tmp_path)
        .output()
        .expect("run luau --codegen");
    let _ = fs::remove_file(&tmp_path);
    assert!(
        jit.status.success(),
        "luau --codegen failed:\n{}\n--- LUAU ---\n{}",
        String::from_utf8_lossy(&jit.stderr),
        out.luau_code
    );
    let jit_out = String::from_utf8_lossy(&jit.stdout).to_string();
    assert_eq!(vm_out, jit_out, "VM and --codegen outputs diverged!");
    jit_out
}

fn compile_expect_error(src: &str, safety: SafetyMode, expected_code: &str) {
    let opts = CompileOptions {
        force_safety: Some(safety),
        ..Default::default()
    };
    let out = compile_source("err_test.rsluau", src, None, &opts);
    assert!(
        out.diagnostics.has_errors(),
        "Expected error {} in safety={} mode, but compilation succeeded!",
        expected_code,
        safety
    );
    let has_code = out
        .diagnostics
        .items
        .iter()
        .any(|d| d.code == Some(expected_code));
    assert!(
        has_code,
        "Expected error code {}, got:\n{}",
        expected_code,
        out.diagnostics.render_all(&out.sources, false)
    );
}

#[test]
fn test_enums_match_guards_and_result_try() {
    let src = r#"
enum Shape {
    Circle(f64),
    Rect { w: f64, h: f64 },
    Point,
}

fn area(s: &Shape) -> f64 {
    match s {
        Shape::Circle(r) if *r <= 0.0 => 0.0,
        Shape::Circle(r) => 3.0 * r * r,
        Shape::Rect { w, h } => w * h,
        Shape::Point => 0.0,
    }
}

fn safe_div(a: f64, b: f64) -> Result<f64, String> {
    if b == 0.0 {
        return Err("div0");
    }
    Ok(a / b)
}

fn pipeline(x: f64, y: f64) -> Result<f64, String> {
    let q = safe_div(x, y)?;
    Ok(q + 10.0)
}

fn main() {
    let c = Shape::Circle(2.0);
    let r = Shape::Rect { w: 4.0, h: 5.0 };
    let p = Shape::Point;
    println!("{} {} {}", area(&c), area(&r), area(&p));
    println!("{:?} {:?}", pipeline(20.0, 4.0), pipeline(5.0, 0.0));
    assert!(matches!(c, Shape::Circle(_)));
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "12 20 0\nOk(15) Err(div0)");
}

#[test]
fn test_traits_default_methods_generics_and_derives() {
    let src = r#"
trait Score {
    fn base(&self) -> i32;
    fn doubled(&self) -> i32 {
        self.base() * 2
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Card {
    power: i32,
}

impl Score for Card {
    fn base(&self) -> i32 {
        self.power
    }
}

fn report<T: Score>(item: &T) -> i32 {
    item.doubled()
}

fn main() {
    let a = Card { power: 21 };
    let b = a.clone();
    let d = Card::default();
    assert_eq!(a, b);
    assert_ne!(a, d);
    println!("{} {}", report(&a), d.power);
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "42 0");
}

#[test]
fn test_packed_buffer_struct_and_buffer_vec() {
    let src = r#"
#[packed]
#[derive(Copy, Clone, Debug)]
struct Body {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    flag: u8,
}

fn main() {
    let mut bodies: BufferVec<Body> = BufferVec::with_capacity(4);
    for i in 0..5 {
        let fi = i as f32;
        bodies.push(Body { x: fi, y: fi * 2.0, vx: 1.0, vy: -1.0, flag: 1 });
    }
    for i in 0..bodies.len() {
        bodies[i].x += bodies[i].vx * 10.0;
        bodies[i].y += bodies[i].vy * 10.0;
    }
    println!("len={} [3]=({:.1},{:.1}) flag={}", bodies.len(), bodies[3].x, bodies[3].y, bodies[3].flag);

    let mut floats: BufferVec<f32> = BufferVec::new();
    floats.push(1.5);
    floats.push(2.5);
    floats[0] += 10.0;
    println!("f0={:.1} f1={:.1}", floats[0], floats[1]);
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "len=5 [3]=(13.0,-4.0) flag=1\nf0=11.5 f1=2.5");
}

#[test]
fn test_zero_cost_fused_iterators() {
    let src = r#"
fn main() {
    let sum_evens: i32 = (1..=10).filter(|x| x % 2 == 0).map(|x| x * x).sum();
    let cnt: usize = (0..100).skip(10).take(25).filter(|x| x % 5 == 0).count();
    let folded: i32 = (1..=5).fold(1, |acc, x| acc * x);
    let nums = vec![2, 5, 8, 11, 14];
    let has_gt_10 = nums.iter().any(|v| v > 10);
    let all_pos = nums.iter().all(|v| v > 0);
    let found = nums.iter().find(|v| v > 9);
    let filtered: Vec<i32> = nums.iter().filter(|v| v % 2 == 0).map(|v| v + 1).collect();
    println!("{} {} {} {} {} {:?} {:?}", sum_evens, cnt, folded, has_gt_10, all_pos, found, filtered);
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "220 5 120 true true Some(11) [3, 9, 15]");
}

#[test]
fn test_raii_drop_and_early_return() {
    let src = r#"
struct Guard {
    id: i32,
}

impl Drop for Guard {
    fn drop(&mut self) {
        println!("drop:{}", self.id);
    }
}

fn work(fail: bool) -> Result<i32, String> {
    let _a = Guard { id: 1 };
    let _b = Guard { id: 2 };
    if fail {
        let e: Result<i32, String> = Err("boom");
        let _ = e?;
    }
    Ok(99)
}

fn main() {
    let _ = work(false);
    let _ = work(true);
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "drop:2\ndrop:1\ndrop:2\ndrop:1");
}

#[test]
fn test_luau_keyword_escaping_bitwise_and_labeled_loops() {
    let src = r#"
fn main() {
    let end = 5;
    let local = 3;
    let bits = (0xF0u32 & 0x3Cu32) | (1u32 << 1);
    let mut hit = 0;
    'outer: for i in 0..end {
        for j in 0..local {
            if i == 2 && j == 1 {
                hit = i * 10 + j;
                break 'outer;
            }
        }
    }
    let loop_val = loop {
        break 777;
    };
    println!("{} {} {}", bits, hit, loop_val);
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "50 21 777");
}

#[test]
fn test_progressive_safety_modes_easy_vs_ergonomic_vs_strict() {
    // 1. Use-after-move: ALLOWED in `easy`, REJECTED (E0020) in `ergonomic` and `strict`!
    let move_src = r#"
fn consume(s: String) {
    println!("{}", s);
}
fn main() {
    let name = String::from("Hero");
    consume(name);
    println!("{}", name);
}
"#;
    let out = compile_analyze_and_run(move_src, SafetyMode::Easy);
    assert_eq!(out.trim(), "Hero\nHero");
    compile_expect_error(move_src, SafetyMode::Ergonomic, "E0020");
    compile_expect_error(move_src, SafetyMode::Strict, "E0020");

    // 2. Mutating while immutably borrowed: ALLOWED in `easy` & `ergonomic`, REJECTED (E0021) in `strict`!
    let alias_src = r#"
fn main() {
    let mut v = vec![1, 2, 3];
    let r = &v;
    v.push(4);
    println!("{}", r.len());
}
"#;
    let out_easy = compile_analyze_and_run(alias_src, SafetyMode::Easy);
    assert_eq!(out_easy.trim(), "4");
    let out_erg = compile_analyze_and_run(alias_src, SafetyMode::Ergonomic);
    assert_eq!(out_erg.trim(), "4");
    compile_expect_error(alias_src, SafetyMode::Strict, "E0021");

    // 3. NLL (Non-Lexical Lifetime): borrow ends before mutation -> ALLOWED even in `strict`!
    let nll_src = r#"
fn main() {
    let mut v = vec![1, 2, 3];
    let r = &v;
    println!("{}", r.len());
    v.push(4);
    println!("{}", v.len());
}
"#;
    let out_nll = compile_analyze_and_run(nll_src, SafetyMode::Strict);
    assert_eq!(out_nll.trim(), "3\n4");

    // 4. Double mutable borrow in same call -> REJECTED (E0022) in `strict`!
    let double_mut_src = r#"
fn pair(a: &mut Vec<i32>, b: &mut Vec<i32>) {
    a.push(1);
    b.push(2);
}
fn main() {
    let mut v = vec![0];
    pair(&mut v, &mut v);
}
"#;
    compile_expect_error(double_mut_src, SafetyMode::Strict, "E0022");

    // 5. Dangling local reference return -> REJECTED (E0026) in `strict`!
    let dangling_src = r#"
fn bad() -> &i32 {
    let local_x = 123;
    &local_x
}
fn main() {
    let _ = bad();
}
"#;
    compile_expect_error(dangling_src, SafetyMode::Strict, "E0026");
}

#[test]
fn test_static_correctness_errors() {
    // E0003: mutating immutable variable
    compile_expect_error("fn main() { let x = 5; x = 10; }", SafetyMode::Easy, "E0003");

    // E0005: non-exhaustive match
    compile_expect_error(
        "enum Color { Red, Green, Blue }\nfn main() { let c = Color::Red; match c { Color::Red => {} Color::Green => {} } }",
        SafetyMode::Easy,
        "E0005",
    );

    // E0006: invalid `?` inside non-Result/Option function
    compile_expect_error(
        "fn main() { let o: Option<i32> = Some(1); let _ = o?; }",
        SafetyMode::Easy,
        "E0006",
    );

    // E0007: unsatisfied trait bound
    compile_expect_error(
        "trait Fly { fn fly(&self); }\nstruct Rock {}\nfn launch<T: Fly>(x: &T) { x.fly(); }\nfn main() { let r = Rock {}; launch(&r); }",
        SafetyMode::Easy,
        "E0007",
    );

    // E0008: invalid field type in #[packed] struct
    compile_expect_error(
        "#[packed]\nstruct Bad { name: String }\nfn main() {}",
        SafetyMode::Easy,
        "E0008",
    );
}

#[test]
fn test_hashmap_closures_strings_and_option_methods() {
    let src = r#"
fn apply(x: i32, f: fn(i32) -> i32) -> i32 {
    f(x)
}

fn main() {
    let mut scores: HashMap<String, i32> = HashMap::new();
    scores.insert("alice", 100);
    scores.insert("bob", 85);
    let a = scores.get("alice").unwrap_or(0);
    let c = scores.get("charlie").map(|v| v * 2).unwrap_or(-1);
    let res = apply(7, |n| n * 6);
    let greeting = "  hello rust in luau  ".trim().to_uppercase();
    println!("{} {} {} {} len={}", a, c, res, greeting, scores.len());
}
"#;
    let out = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(out.trim(), "100 -1 42 HELLO RUST IN LUAU len=2");
}

#[test]
fn test_roblox_module_generation() {
    let src = r#"
#![module]
#![safety(strict)]

use roblox::*;

pub fn boost_speed(dir: Vector3, mult: f64) -> Vector3 {
    dir.Unit * mult
}

pub fn has_child(name: String) -> bool {
    workspace.FindFirstChild(name).is_some()
}
"#;
    let opts = CompileOptions::default();
    let out = compile_source("combat.rsluau", src, None, &opts);
    assert!(!out.diagnostics.has_errors(), "{}", out.diagnostics.render_all(&out.sources, false));
    assert!(out.luau_code.contains("--!strict"));
    assert!(out.luau_code.contains("--!native"));
    assert!(out.luau_code.contains("workspace:FindFirstChild(name)"));
    assert!(out.luau_code.contains("return {\n\tboost_speed = boost_speed,\n\thas_child = has_child,\n}"));
}

#[test]
fn test_dce_loop_hoisting_and_clean_parens() {
    let src = r#"
#[packed]
#[derive(Copy, Clone, Debug, PartialEq)]
struct Node {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
}

fn dead_helper(a: i32) -> i32 {
    a * 999
}

fn main() {
    let mut nodes: BufferVec<Node> = BufferVec::with_capacity(8);
    for i in 0..4 {
        nodes.push(Node { x: i as f32, y: 0.0, vx: 2.0, vy: 3.0 });
    }
    for i in 0..nodes.len() {
        nodes[i].x += nodes[i].vx * 0.5;
        nodes[i].y += nodes[i].vy * 0.5;
    }
    let s: i32 = (1..=10).filter(|x| x % 2 == 0).map(|x| x * x).sum();
    println!("{:.1} {:.1} {}", nodes[2].x, nodes[2].y, s);
}
"#;
    let opts = CompileOptions::default();
    let out = compile_source("clean.rsluau", src, None, &opts);
    assert!(!out.diagnostics.has_errors());
    // DCE must prune unused dead_helper and unused derived methods!
    assert!(!out.luau_code.contains("dead_helper"));
    assert!(!out.luau_code.contains("Node__clone"));
    assert!(!out.luau_code.contains("Node__debug_str"));
    assert!(out.stats.dead_fns_eliminated >= 3);
    // Loop BufferVec hoisting must emit `_nodes_buf` and `_i_off`!
    assert!(out.luau_code.contains("local _nodes_buf: buffer = nodes.buf"));
    assert!(out.luau_code.contains("local _i_off: number = i * 16"));
    // Clean negated filter check without ugly double parens!
    assert!(out.luau_code.contains("if _it_"));
    assert!(out.luau_code.contains("% 2 ~= 0 then continue end"));
    // Also verify 0-warning luau-analyze + identical VM/codegen runtime output!
    let stdout = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(stdout.trim(), "3.0 1.5 220");
}

#[test]
fn test_async_await_spawn_and_pcall_result() {
    let src = r#"
async fn compute_bonus(base: i32) -> i32 {
    base * 3
}

fn safe_work(v: i32) -> i32 {
    v + 70
}

async fn run_flow() -> Result<i32, String> {
    let direct = compute_bonus(10).await;
    let h = spawn!(compute_bonus(5));
    let spawned = h.await;
    let ok_val = pcall_result(|| safe_work(7))?;
    Ok(direct + spawned + ok_val)
}

async fn main() {
    let out = run_flow().await;
    println!("{:?}", out);
}
"#;
    let stdout = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(stdout.trim(), "Ok(122)");

    // Verify `try_pcall!` catches runtime panics into `Err(...)` cleanly (`#![no_native]` avoids ARM64 CLI unwind quirk)
    let err_src = r#"
#![no_native]

fn risky(fail: bool) -> i32 {
    if fail {
        panic!("boom");
    }
    42
}

fn main() {
    let ok_r = try_pcall!(risky(false));
    let err_r = try_pcall!(risky(true));
    println!("{} {}", ok_r.is_ok(), err_r.is_err());
}
"#;
    let err_out = compile_analyze_and_run_vm(err_src, SafetyMode::Strict);
    assert_eq!(err_out.trim(), "true true");

    // `.await` outside `async fn` must fail with E0009!
    compile_expect_error(
        "async fn foo() -> i32 { 1 }\nfn main() { let _ = foo().await; }",
        SafetyMode::Easy,
        "E0009",
    );
}

#[test]
fn test_roblox_ui_kit_and_async_datastore_compile_cleanly() {
    use rsluau::expand::ScriptKind;

    let ui_src = fs::read_to_string("examples/06_roblox_ui_kit.rsluau").expect("read ui kit example");
    let ui_out = compile_source("06_roblox_ui_kit.rsluau", &ui_src, None, &CompileOptions::default());
    assert!(
        !ui_out.diagnostics.has_errors(),
        "{}",
        ui_out.diagnostics.render_all(&ui_out.sources, false)
    );
    assert_eq!(ui_out.script_kind, ScriptKind::Module);
    assert!(ui_out.luau_code.contains("UDim2.fromOffset(width, height)"));
    assert!(ui_out.luau_code.contains("Color3.fromRGB(28, 30, 38)"));
    assert!(ui_out.luau_code.contains("ConnectionGuard__drop(_guard)"));
    assert!(ui_out.luau_code.contains("local _rows_buf: buffer = rows.buf"));

    let ds_src =
        fs::read_to_string("examples/07_roblox_async_datastore.rsluau").expect("read datastore example");
    let ds_out = compile_source(
        "07_roblox_async_datastore.rsluau",
        &ds_src,
        None,
        &CompileOptions::default(),
    );
    assert!(
        !ds_out.diagnostics.has_errors(),
        "{}",
        ds_out.diagnostics.render_all(&ds_out.sources, false)
    );
    assert_eq!(ds_out.script_kind, ScriptKind::Server);
    assert!(ds_out.luau_code.contains("game:GetService(\"DataStoreService\")"));
    assert!(ds_out.luau_code.contains("_rs_pcall("));
    assert!(ds_out.luau_code.contains("_rs_spawn("));
    assert!(ds_out.luau_code.contains("_rs_await("));
    assert!(ds_out.luau_code.contains("SessionLock__drop(_lock)"));
}


fn assert_all_levels(src: &str, expected: &str) {
    for level in [OptLevel::O0, OptLevel::O1, OptLevel::O2, OptLevel::O3] {
        let stdout = compile_at_level(src, SafetyMode::Strict, true, level);
        assert_eq!(stdout.trim_end(), expected, "{level:?}");
    }
}

#[test]
fn mixed_buffer_strides_preserve_adjacent_fields() {
    let src = r#"
#[packed]
struct A { x: i32 }
#[packed]
struct B { x: i32, y: i32 }
fn main() {
    let mut a: BufferVec<A> = BufferVec::with_capacity(2);
    let mut b: BufferVec<B> = BufferVec::with_capacity(2);
    for i in 0..2 {
        a.push(A { x: i + 1 });
        b.push(B { x: i + 3, y: i + 10 });
    }
    for i in 0..2 {
        a[i].x += a[i].x;
        b[i].x += b[i].x;
    }
    println!("{} {} {}", a[1].x, b[1].x, b[0].y);
}
"#;
    assert_all_levels(src, "4 8 10");
}

#[test]
fn signed_math_and_bit32_agree_across_levels() {
    let src = r#"
fn main() {
    let x: i32 = -5;
    let y: i32 = 2;
    let mut t = 24;
    t /= 1 + y;
    let mut r = x;
    r %= 3;
    println!("{} {} {} {} {}", x / 3, x % 3, -5 % 3, -(-x), -(-2));
    println!("{} {} {} {}", t, r, 1 << 32, 2 * (5 % 3));
    println!("{} {} {} {}", x / 10, x % 5, x % 2 == 0, x % 4 != 0);
    println!("{} {} {}", -1 & -1, 1 << 31, !!(-1));
}
"#;
    assert_all_levels(src, "-1 -2 -2 -5 2\n8 -2 0 4\n0 0 false true\n4294967295 2147483648 4294967295");
}

#[test]
fn scalar_constants_respect_local_bindings() {
    let src = r#"
const X: i32 = 42;
fn main() {
    println!("{}", X);
    let mut X = 5;
    X = 8;
    println!("{}", X);
}
"#;
    let stdout = compile_analyze_and_run(src, SafetyMode::Strict);
    assert_eq!(stdout.trim(), "42\n8");
    compile_expect_error("const X: i32 = 1; fn main() { X = 2; }", SafetyMode::Easy, "E0003");
}

#[test]
fn invalid_buffer_indices_are_diagnostics() {
    for index in ["-1", "1.5", "true"] {
        let src = format!(
            "fn main() {{ let mut x: BufferVec<i32> = BufferVec::with_capacity(4); x[{index}] = 1; }}"
        );
        compile_expect_error(&src, SafetyMode::Easy, "E0002");
    }
}

#[test]
fn unicode_escapes_and_nul_keep_character_boundaries() {
    let src = r#"
fn main() {
    println!("{}", "\ế");
    println!("{}", '\ế');
    println!("{}", "a\012b");
}
"#;
    assert_all_levels(src, "\\ế\nế\na\012b");
}

#[test]
fn extreme_integer_folds_do_not_panic() {
    let src = r#"
fn main() {
    let x = -9223372036854775807 - 1;
    println!("{} {} {}", (-9223372036854775807 - 1) / -1, x % -1, -x);
}
"#;
    for level in [OptLevel::O0, OptLevel::O1, OptLevel::O2, OptLevel::O3] {
        let opts = CompileOptions { opt_level: level, ..Default::default() };
        let out = compile_source("limits.rsluau", src, None, &opts);
        assert!(!out.diagnostics.has_errors(), "{}", out.diagnostics.render_all(&out.sources, false));
    }
}

#[test]
fn if_let_merges_moves_from_both_branches() {
    let src = r#"
fn consume(s: String) { println!("{}", s); }
fn main() {
    let opt: Option<i32> = Some(1);
    let name = String::from("Hero");
    if let Some(n) = opt { consume(name); } else { println!("none"); }
    println!("{}", name);
}
"#;
    for mode in [SafetyMode::Ergonomic, SafetyMode::Strict] {
        compile_expect_error(src, mode, "E0020");
        let other = src.replace("consume(name);", "println!(\"{}\", n);")
            .replace("println!(\"none\");", "consume(name);");
        compile_expect_error(&other, mode, "E0020");
    }
}

#[test]
fn roblox_script_kinds_reject_mismatched_operations() {
    for (side, operation) in [
        ("server", r#"event.FireServer("ping");"#),
        ("server", "let signal = event.OnClientEvent;"),
        ("server", "let player = PLAYERS.LocalPlayer;"),
        ("client", r#"event.FireAllClients("pong");"#),
        ("client", "let signal = event.OnServerEvent;"),
        ("client", r#"let store = DATASTORE_SERVICE.GetDataStore("data");"#),
    ] {
        let src = format!(
            "#![{side}]\nuse roblox::*;\nfn send(event: RemoteEvent) {{ {operation} }}\nfn main() {{}}"
        );
        compile_expect_error(&src, SafetyMode::Easy, "E0010");
        for other in [if side == "server" { "client" } else { "server" }, "module"] {
            let valid = src.replacen(side, other, 1);
            let out = compile_source("test.rsluau", &valid, None, &CompileOptions::default());
            assert!(!out.diagnostics.has_errors(), "{}", out.diagnostics.render_all(&out.sources, false));
        }
    }
    compile_expect_error("#![client]\n#![server]\nfn main() {}", SafetyMode::Strict, "E0001");
}

#[test]
fn loop_local_buffers_stay_inside_the_loop() {
    let src = r#"
#[packed]
struct Point { x: i32 }
fn main() {
    let mut total = 0;
    for i in 0..2 {
        let mut points: BufferVec<Point> = BufferVec::with_capacity(2);
        points.push(Point { x: 2 });
        points.push(Point { x: 4 });
        points[i].x += points[i].x;
        total += points[i].x;
    }
    println!("{}", total);
}
"#;
    assert_all_levels(src, "12");
}
