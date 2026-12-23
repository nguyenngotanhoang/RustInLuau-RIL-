use super::{fatal, CommonFlags, OptLevel, SafetyMode};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

fn manifest_path(f: &CommonFlags) -> Option<PathBuf> {
    if let Some(input) = f.positional.first() {
        let path = Path::new(input);
        return (path.file_name()? == "rsluau.toml").then(|| path.to_owned());
    }
    let cwd = std::env::current_dir().unwrap_or_else(|e| fatal(&e.to_string()));
    cwd.ancestors()
        .map(|dir| dir.join("rsluau.toml"))
        .find(|file| file.try_exists().unwrap_or_else(|e| fatal(&e.to_string())))
}

pub(super) fn configure(cmd: &str, f: &mut CommonFlags) {
    if !matches!(
        cmd,
        "build" | "watch" | "check" | "run" | "bench" | "inspect"
    ) {
        return;
    }
    let Some(path) = manifest_path(f) else { return };
    let root = path.parent().unwrap_or(Path::new("."));
    let source =
        fs::read_to_string(&path).unwrap_or_else(|e| fatal(&format!("{}: {}", path.display(), e)));
    let mut project = false;
    let mut found = false;
    let mut seen = HashSet::new();
    for (i, line) in source.lines().enumerate() {
        let line = line.trim_start_matches('\u{feff}').trim();
        let invalid = |msg: &str| -> ! { fatal(&format!("{}:{}: {}", path.display(), i + 1, msg)) };
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            project = line.split('#').next().unwrap_or("").trim() == "[project]";
            if project && found {
                invalid("duplicate [project] section");
            }
            found |= project;
            continue;
        }
        if !project {
            continue;
        }
        let Some((key, raw)) = line.split_once('=') else {
            invalid("expected key = value");
        };
        let key = key.trim();
        if !matches!(key, "safety" | "template" | "opt_level") {
            continue;
        }
        if !seen.insert(key) {
            invalid(&format!("duplicate project setting {key}"));
        }
        let raw = raw.split('#').next().unwrap_or("").trim();
        let value = raw
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| raw.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(raw);
        match key {
            "safety" => {
                f.opts.default_safety = SafetyMode::parse(value)
                    .unwrap_or_else(|| invalid("expected safety easy, ergonomic or strict"));
            }
            "template" => match value {
                "roblox" => f.rojo_naming = true,
                "cli" | "ecs" => {}
                _ => invalid("expected template cli, ecs or roblox"),
            },
            "opt_level" => {
                let level = OptLevel::parse(value)
                    .unwrap_or_else(|| invalid("expected opt_level 0, 1, 2 or 3"));
                if !f.explicit_opt {
                    f.opts.opt_level = level;
                }
            }
            _ => unreachable!(),
        }
    }
    if !found {
        fatal(&format!("{}: missing [project] section", path.display()));
    }
    let mut input = root.join("src");
    if matches!(cmd, "run" | "inspect" | "bench") {
        input.push("main.rsluau");
        if !input.is_file() {
            fatal("no src/main.rsluau entry point, pass a source file explicitly");
        }
    } else if !input.is_dir() {
        fatal(&format!("missing source directory {}", input.display()));
    }
    if matches!(cmd, "build" | "watch") && f.output.is_none() {
        f.output = Some(root.join("dist"));
    }
    f.positional = vec![input
        .into_os_string()
        .into_string()
        .unwrap_or_else(|_| fatal("invalid project path"))];
}
