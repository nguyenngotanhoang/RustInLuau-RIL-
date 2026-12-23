use rsluau::optimize::OptLevel;
use rsluau::{compile_source, CompileOptions};
use std::fs;
use std::process::Command;

pub fn check(name: &str, source: &str, expected: &str) {
    check_run(name, source, Ok(expected));
}

pub fn check_run(name: &str, source: &str, expected: Result<&str, &str>) {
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
        let path = std::env::temp_dir().join(format!(
            "rsluau_runtime_{}_{}.luau",
            name,
            std::process::id()
        ));
        fs::write(&path, &result.luau_code).unwrap();
        for (tool, args, output) in [
            ("luau-analyze", &[][..], Ok("")),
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
            let output = match output {
                Ok(output) => output,
                Err(message) => {
                    assert!(
                        !run.status.success()
                            && String::from_utf8_lossy(&run.stderr).contains(message),
                        "{opt_level:?} {tool}: {run:?}\n{}",
                        result.luau_code
                    );
                    continue;
                }
            };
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
