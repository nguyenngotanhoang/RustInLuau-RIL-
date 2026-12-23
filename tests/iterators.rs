mod common;

use common::{check, check_run};
use rsluau::optimize::OptLevel;
use rsluau::{compile_source, CompileOptions};

#[test]
fn independent_stage_counters() {
    check(
        "counters",
        r#"
fn main() {
    let a = (0..12).skip(2).skip(3).take(4).take(3).sum();
    let b = (1..=20).take(7).filter(|x| x % 2 == 0).skip(1).take(4).sum();
    let xs = vec![4, 5, 6, 7, 8, 9];
    let c = xs.iter().skip(1).take(4).skip(1).take(2).sum();
    let d = (1..=5).enumerate().skip(2).enumerate().map(|pair| pair.0).sum();
    let e = (1..=5).enumerate().skip(2).enumerate().map(|pair| (pair.1).0).sum();
    println!("{} {} {} {} {}", a, b, c, d, e);
}
"#,
        "18 10 13 3 9",
    );
}

#[test]
fn limits_are_eager_and_items_are_lazy() {
    check(
        "order",
        r#"
fn start() -> i32 { println!("start"); 1 }
fn end_value() -> i32 { println!("end"); 8 }
fn offset() -> usize { println!("skip"); 1 }
fn limit() -> usize { println!("take"); 2 }
fn initial() -> i32 { println!("init"); 10 }
fn trace(x: i32) -> i32 { println!("item {}", x); x }
fn main() {
    let v = (start()..end_value()).map(|x| trace(x)).skip(offset()).take(limit()).fold(initial(), |a, b| a + b);
    let w = (0..10).map(|x| trace(x)).take(0).count();
    let y = (1..6).map(|x| trace(x)).take(2).filter(|x| x > 3).count();
    let z = (0..0).take(limit()).count();
    println!("{} {} {} {}", v, w, y, z);
}
"#,
        "start\nend\nskip\ntake\ninit\nitem 1\nitem 2\nitem 3\nitem 1\nitem 2\ntake\n15 0 0 0",
    );
}

#[test]
fn ignored_consumer_keeps_short_circuit_effects() {
    check(
        "effects",
        r#"
fn visit(x: i32) -> bool { println!("visit {}", x); x == 2 }
fn main() {
    (1..10).any(|x| visit(x));
    (2..10).all(|x| visit(x));
    (2..10).find(|x| visit(x));
}
"#,
        "visit 1\nvisit 2\nvisit 2\nvisit 3\nvisit 2",
    );
}

#[test]
fn stepped_ranges_preserve_boundaries_and_remaining_stages() {
    check(
        "stride",
        r#"
fn main() {
    let a = (-8..9).filter(|x| x % 3 == 0).skip(1).take(3).map(|x| x * x).sum();
    let b = (1..=20).filter(|x| x % 4 == 0).skip(1).take(3).sum();
    let c = (1..20).filter(|x| x % 4 == 0).skip(1).count();
    let d = (0..=3).take(0).sum();
    let e = (10..2).count();
    println!("{} {} {} {} {}", a, b, c, d, e);
}
"#,
        "18 36 3 0 0",
    );
}

#[test]
fn o3_reduces_only_pure_bounded_prefixes() {
    let source = r#"
fn main() {
    let a = (-10..=8).filter(|x| x % 3 == 0).sum();
    let b = (1..20).skip(1).filter(|x| 0 == x % 4).take(3).count();
    let c = (1..=19).filter(|x| x % 4 == 0).map(|x| x + 1).sum();
    println!("{} {} {}", a, b, c);
}
"#;
    check("pure", source, "-9 3 44");
    assert_eq!(CompileOptions::default().opt_level, OptLevel::O2);
    let opts = CompileOptions {
        opt_level: OptLevel::O3,
        ..Default::default()
    };
    let result = compile_source("pure", source, None, &opts);
    assert_eq!(result.stats.ranges_specialized, 3);
    assert_eq!(result.luau_code.matches("for _it_").count(), 1);
    assert!(result.luau_code.contains("= 4, 19, 4 do"));
    assert!(result.luau_code.contains("--!optimize 2\n"));
    let fallback = r#"
fn main() {
    let a = (0..=2147483647).sum();
    let b = (1..5).map(|x| x + 1).filter(|x| x % 2 == 0).sum();
    println!("{} {}", a, b);
}
"#;
    let result = compile_source("fallback", fallback, None, &opts);
    assert!(!result.diagnostics.has_errors());
    assert_eq!(result.stats.ranges_specialized, 0);
    assert_eq!(result.luau_code.matches("for _it_").count(), 2);
}

#[test]
fn step_by_ranges_and_slices() {
    let source = r#"
fn main() {
    let a = (1..=10).step_by(3).sum();
    let b = (1..10).step_by(3).count();
    let c = (-4..=5).step_by(3).map(|v| v * v).sum();
    let d = (0..0).step_by(2).count();
    let xs = vec![1, 2, 3, 4, 5, 6, 7];
    let e = xs.iter().step_by(2).sum();
    let ys = [7, 8, 9, 10];
    let f = ys.iter().step_by(3).sum();
    let mut zs: BufferVec<i32> = BufferVec::new();
    zs.push(10);
    zs.push(20);
    zs.push(30);
    let g = zs.iter().step_by(2).sum();
    println!("{} {} {} {} {} {} {}", a, b, c, d, e, f, g);
}
"#;
    check("steps", source, "22 3 46 0 16 17 40");
    let opts = CompileOptions {
        opt_level: OptLevel::O3,
        ..Default::default()
    };
    let result = compile_source("steps", source, None, &opts);
    assert!(result.luau_code.contains("local a: number = 22"));
    assert!(result.luau_code.contains("local b: number = 3"));
    assert!(result.luau_code.contains("= -4, 5, 3 do"));
    assert!(result.luau_code.contains("= 1, #xs, 2 do"));
}

#[test]
fn step_by_preserves_stage_order() {
    check(
        "adapters",
        r#"
fn jump() -> usize { println!("step"); 2 }
fn trace(x: i32) -> i32 { println!("item {}", x); x }
fn main() {
    let a = (1..=15).skip(1).step_by(3).take(3).sum();
    let b = (1..=15).step_by(3).skip(1).take(3).sum();
    let c = (1..=20).filter(|x| x % 2 == 0).step_by(2).step_by(3).sum();
    let d = (1..=9).enumerate().step_by(2).map(|pair| pair.0).sum();
    let e = (1..=9).step_by(2).enumerate().map(|pair| pair.0).sum();
    let xs = vec![1, 2, 3, 4, 5, 6];
    let f = xs.iter().filter(|x| x > 1).step_by(jump()).take(2).sum();
    let g = (1..8).map(|x| trace(x)).step_by(jump()).take(2).sum();
    let h = (1..5).step_by(jump()).sum();
    println!("{} {} {} {} {} {} {} {}", a, b, c, d, e, f, g, h);
}
"#,
        "step\nstep\nitem 1\nitem 2\nitem 3\nstep\n15 21 16 20 10 6 4 4",
    );
}

#[test]
fn step_by_rejects_invalid_arguments() {
    for arg in ["", "1, 2", "true", "1.5", "0", "-1", "\"2\""] {
        let source = format!("fn main() {{ let n = (1..10).step_by({arg}).count(); }}");
        let out = compile_source("invalid", &source, None, &CompileOptions::default());
        let errors = out.diagnostics.render_all(&out.sources, false);
        assert!(
            errors.contains("E0002") && errors.contains("step_by"),
            "{arg}: {errors}"
        );
    }
    check_run(
        "zero_step",
        r#"
fn zero() -> usize { 0 }
fn main() {
    let n = (0..0).step_by(zero()).count();
    println!("{}", n);
}
"#,
        Err("step_by requires a positive integer"),
    );
}

#[test]
fn step_by_for_loops_support_patterns_and_control_flow() {
    check(
        "for_steps",
        r#"
fn main() {
    let mut total = 0;
    for x in (1..=10).step_by(2) {
        if x == 3 { continue; }
        if x > 6 { break; }
        total += x;
    }
    let xs = vec![2, 4, 6, 8, 10, 12];
    for (idx, val) in xs.iter().step_by(2).enumerate() {
        println!("{} {}", idx, val);
    }
    for y in (1..=10).filter(|v| v % 2 == 0).step_by(2).take(2) {
        let nested = (0..y).step_by(2).sum();
        total += nested;
    }
    println!("{}", total);
}
"#,
        "0 2\n1 6\n2 10\n12",
    );
}

#[test]
fn for_loops_preserve_fused_adapter_order() {
    check(
        "for_chain",
        r#"
fn main() {
    let mut total = 0;
    for x in (0..10).filter(|v| v % 2 == 0).take(3) {
        total += x;
    }
    let xs = vec![1, 2, 3, 4, 5];
    for (idx, val) in xs.iter().skip(1).map(|v| v * 2).enumerate().take(2) {
        println!("{} {}", idx, val);
    }
    for plain in 1..=2 {
        total += plain;
    }
    for data in xs.iter() {
        total += data;
    }
    println!("{}", total);
}
"#,
        "0 4\n1 6\n24",
    );
}

#[test]
fn storing_an_unconsumed_adapter_reports_an_error() {
    let src = "fn main() { let steps = (0..5).step_by(2); }";
    let out = compile_source("stored", src, None, &CompileOptions::default());
    assert!(out.diagnostics.has_errors());
    assert!(out
        .diagnostics
        .render_all(&out.sources, false)
        .contains(".collect()"));
    assert!(out.luau_code.is_empty());
}
