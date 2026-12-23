use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Watch {
    dir: PathBuf,
    child: Child,
}

impl Watch {
    fn start(name: &str, target: &str, out: &str, files: &[(&str, &str)]) -> Self {
        let dir =
            std::env::temp_dir().join(format!("rsluau_watch_{}_{}", std::process::id(), name));
        fs::create_dir(&dir).unwrap();
        for (path, content) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let child = Command::new(env!("CARGO_BIN_EXE_rsluau"))
            .args(["watch", target, "-o", out, "--no-color", "--rojo"])
            .current_dir(&dir)
            .stdout(fs::File::create(dir.join("stdout")).unwrap())
            .stderr(fs::File::create(dir.join("stderr")).unwrap())
            .spawn()
            .unwrap();
        Self { dir, child }
    }

    fn wait_for(&self, file: &str, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !read(self.dir.join(file)).contains(expected) {
            assert!(
                Instant::now() < deadline,
                "missing {expected:?} in {file}\n{}\n{}",
                read(self.dir.join("stdout")),
                read(self.dir.join("stderr"))
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn read(file: impl AsRef<Path>) -> String {
    fs::read_to_string(file).unwrap_or_default()
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn preserves_directory_layout_and_rojo_names() {
    let watch = Watch::start(
        "layout",
        "src",
        "out/dist",
        &[
            ("src/a/main.rsluau", r#"fn main() { println!("alpha"); }"#),
            ("src/b/main.rsluau", "mod dep; fn main() { say(); }"),
            ("src/b/dep/mod.rs", r#"fn say() { println!("beta"); }"#),
            ("src/app.rsluau", "#![server]\nfn main() {}"),
        ],
    );
    watch.wait_for("out/dist/a/main.luau", "alpha");
    watch.wait_for("out/dist/b/main.luau", "beta");
    watch.wait_for("out/dist/app.server.luau", "--!strict");
    fs::write(
        watch.dir.join("src/b/dep/mod.rs"),
        r#"fn say() { println!("updated"); }"#,
    )
    .unwrap();
    watch.wait_for("out/dist/b/main.luau", "updated");
    assert_eq!(
        read(watch.dir.join("stdout")).matches("[change]").count(),
        4
    );
}

#[test]
fn tracks_module_resolution_even_after_errors() {
    let watch = Watch::start(
        "modules",
        "main.rsluau",
        "out/main.luau",
        &[
            ("main.rsluau", "mod dep; fn main() { say(); }"),
            ("dep.rs", r#"fn say() { println!("first"); }"#),
        ],
    );
    let dep = watch.dir.join("dep.rs");
    let preferred = watch.dir.join("dep.rsluau");
    watch.wait_for("out/main.luau", "first");
    fs::write(&dep, r#"fn say() { println!("second"); }"#).unwrap();
    watch.wait_for("out/main.luau", "second");
    fs::write(&preferred, r#"fn say() { println!("override"); }"#).unwrap();
    watch.wait_for("out/main.luau", "override");
    fs::remove_file(preferred).unwrap();
    watch.wait_for("out/main.luau", "second");
    fs::remove_file(&dep).unwrap();
    watch.wait_for("stderr", "E0004");
    fs::write(dep, r#"fn say() { println!("restored"); }"#).unwrap();
    watch.wait_for("out/main.luau", "restored");
}

#[test]
fn reports_write_failure_without_claiming_success() {
    let watch = Watch::start(
        "failure",
        "src",
        "out",
        &[("src/main.rsluau", "fn main() {}"), ("out", "unchanged")],
    );
    watch.wait_for("stderr", "failed writing");
    assert_eq!(read(watch.dir.join("out")), "unchanged");
    assert!(!read(watch.dir.join("stdout")).contains("Built"));
}

#[test]
fn rejects_overwriting_the_watched_source() {
    let source = "fn main() {}";
    let watch = Watch::start(
        "same_file",
        "main.rsluau",
        "./main.rsluau",
        &[("main.rsluau", source)],
    );
    watch.wait_for("stderr", "refusing to overwrite");
    assert_eq!(read(watch.dir.join("main.rsluau")), source);
}

#[test]
fn build_protects_source_and_modules() {
    let dir = std::env::temp_dir().join(format!("rsluau_build_{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source = "mod dep; fn main() { say(); }";
    let module = r#"fn say() { println!("ok"); }"#;
    fs::write(dir.join("main.rsluau"), source).unwrap();
    fs::write(dir.join("dep.rs"), module).unwrap();
    for out in ["./main.rsluau", "dep.rs", "nested/app.luau"] {
        let result = Command::new(env!("CARGO_BIN_EXE_rsluau"))
            .args(["build", "main.rsluau", "-o", out])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(result.status.success(), out == "nested/app.luau");
    }
    assert_eq!(read(dir.join("main.rsluau")), source);
    assert_eq!(read(dir.join("dep.rs")), module);
    assert!(read(dir.join("nested/app.luau")).contains("ok"));
    fs::remove_dir_all(dir).unwrap();
}
