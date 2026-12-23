use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("ril-project-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn run(&self, dir: &str, args: &[&str], success: bool) -> String {
        let Output {
            stdout,
            stderr,
            status,
        } = Command::new(env!("CARGO_BIN_EXE_rsluau"))
            .current_dir(self.0.join(dir))
            .args(args)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(
            status.code(),
            Some(if success { 0 } else { 1 }),
            "{args:?} {output}"
        );
        output
    }

    fn write(&self, path: &str, text: &str) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn read(&self, path: impl AsRef<Path>) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn project_defaults_and_explicit_overrides() {
    let p = Project::new("defaults");
    p.write(
        "app/rsluau.toml",
        "[project]\r\nsafety = 'strict'\r\nopt_level = 3 # fast\r\ntemplate = \"cli\"\r\n",
    );
    p.write("app/src/main.rsluau", r#"fn main() {println!("ok");}"#);
    p.write("app/src/lib/other.rsluau", "#![safety(easy)]\nfn main() {}");
    p.run("app/src/lib", &["build"], true);
    assert!(p.read("app/dist/main.luau").contains("safety=strict | -O3"));
    assert!(p
        .read("app/dist/lib/other.luau")
        .contains("safety=easy | -O3"));
    p.run(
        "",
        &[
            "build",
            "app/rsluau.toml",
            "--safety=ergonomic",
            "-O1",
            "-o",
            "out",
        ],
        true,
    );
    assert!(p
        .read("out/lib/other.luau")
        .contains("safety=ergonomic | -O1"));
    assert!(p.run("app", &["run", "--vm"], true).contains("ok"));
    assert!(p
        .run("app", &["inspect", "--release"], true)
        .contains("safety=strict | -O2"));
    assert!(p
        .run("app", &["check", "src/main.rsluau"], true)
        .contains("ergonomic, -O2"));
}

#[test]
fn invalid_project_reports_setting_and_line() {
    let p = Project::new("invalid");
    for setting in [
        "opt_level = 4",
        "safety = 'strct'",
        "template = 'mobile'",
        "opt_level=1\nopt_level=2",
    ] {
        p.write("rsluau.toml", &format!("[project]\n{setting}"));
        let message = p.run("", &["build"], false);
        assert!(
            message.contains(if setting.contains('\n') {
                "rsluau.toml:3:"
            } else {
                "rsluau.toml:2:"
            }),
            "{message}"
        );
    }
}

#[test]
fn init_keeps_existing_files_and_rojo_layout() {
    let p = Project::new("init");
    p.write("game/src/client/HudController.rsluau", "existing");
    p.run("", &["init", "game", "--template=roblox"], false);
    assert_eq!(p.read("game/src/client/HudController.rsluau"), "existing");
    assert!(!p.0.join("game/rsluau.toml").exists());
    p.run("", &["init", "new", "--template=roblox"], true);
    p.run("new", &["build"], true);
    for file in [
        "client/HudController.client.luau",
        "server/GameServer.server.luau",
        "shared/Combat.luau",
    ] {
        assert!(p.read(format!("new/dist/{file}")).contains("--!strict"));
    }
    p.run("new", &["build", "--emit=tokens"], true);
    p.run("new", &["build", "--emit=ast"], true);
    assert!(p
        .read("new/dist/client/HudController.tokens.txt")
        .contains("Ident"));
    assert!(p
        .read("new/dist/client/HudController.ast.txt")
        .contains("Program"));
    assert!(p
        .read("new/dist/client/HudController.client.luau")
        .contains("--!strict"));
    p.run("", &["init", "new", "--template=roblox"], false);
    p.run("", &["init", "bad", "--template=oops"], false);
    assert!(!p.0.join("bad").exists());
}

#[test]
fn safety_matrix_checks_all_inputs_and_fails_on_errors() {
    let p = Project::new("matrix");
    p.run("", &["check", ".", "--all-modes"], false);
    p.write(
        "a.rsluau",
        r#"fn consume(s:String) { println!("{}",s); }
fn main() { let a = String::from("a"); consume(a); println!("{}",a); }"#,
    );
    p.write("b.rsluau", "fn main() {}");
    let result = p.run("", &["check", ".", "--all-modes"], false);
    assert_eq!(result.matches("PASS").count(), 4, "{result}");
    assert_eq!(result.matches("FAIL").count(), 2, "{result}");
    assert!(result.contains("E0020"));
    p.run(
        "",
        &["check", "b.rsluau", "--all-modes", "--luau-analyze"],
        true,
    );
}
