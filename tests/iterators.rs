use rsluau::optimize::OptLevel;
use rsluau::{compile_source, CompileOptions};
use std::fs;
use std::process::Command;

fn check(name: &str, source: &str, expected: &str) {
    for opt_level in [OptLevel::O0, OptLevel::O1, OptLevel::O2, OptLevel::O3] {
        let opts = CompileOptions {
            opt_level,
            ..Default::default()
        };
        let result = compile_source(name, source, None, &opts);
        assert!(
            !result.diagnostics.has_errors(),
            "{:?}: {}",
            opt_level,
            result.diagnostics.render_all(&result.sources, false)
        );
        let path =
            std::env::temp_dir().join(format!("rsluau_iter_{}_{}.luau", name, std::process::id()));
        fs::write(&path, &result.luau_code).unwrap();
        for (tool, args, output) in [
            ("luau-analyze", &[][..], ""),
            ("luau", &[][..], expected),
            ("luau", &["--codegen"][..], expected),
        ] {
            let local = std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join(".local/bin").join(tool))
                .filter(|path| path.exists());
            let run = Command::new(local.unwrap_or_else(|| tool.into()))
                .args(args)
                .arg(&path)
                .output()
                .unwrap();
            assert!(
                run.status.success() && run.stderr.is_empty(),
                "{opt_level:?} {tool}: {}{}\n{}",
                String::from_utf8_lossy(&run.stderr),
                String::from_utf8_lossy(&run.stdout),
                result.luau_code
            );
            assert_eq!(
                String::from_utf8_lossy(&run.stdout)
                    .trim()
                    .replace("\r\n", "\n"),
                output,
                "{opt_level:?} {tool}\n{}",
                result.luau_code
            );
        }
        fs::remove_file(path).unwrap();
    }
}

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
