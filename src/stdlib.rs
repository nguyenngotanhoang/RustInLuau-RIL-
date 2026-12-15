/// Built-in Roblox & Luau extern declarations loaded automatically when a program
/// writes `use roblox::*;` (or `use roblox::Vector3;`, etc.).
pub const ROBLOX_PRELUDE_SRC: &str = r#"
extern "luau" {
    pub type Vector3 {
        fn Dot(&self, other: Vector3) -> f64;
        fn Cross(&self, other: Vector3) -> Vector3;
        fn Lerp(&self, goal: Vector3, alpha: f64) -> Vector3;
    }

    pub type CFrame {
        fn Lerp(&self, goal: CFrame, alpha: f64) -> CFrame;
        fn Inverse(&self) -> CFrame;
    }

    pub type Color3 {
        fn Lerp(&self, goal: Color3, alpha: f64) -> Color3;
    }

    pub type RBXScriptConnection {
        fn Disconnect(&mut self);
    }

    pub type Instance {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn WaitForChild(&self, name: String) -> Instance;
        fn Destroy(&mut self);
        fn Clone(&self) -> Instance;
        fn GetAttribute(&self, name: String) -> f64;
        fn SetAttribute(&mut self, name: String, value: f64);
    }

    #[luau(global = "Vector3.new")]
    pub fn vec3(x: f64, y: f64, z: f64) -> Vector3;

    #[luau(global = "CFrame.new")]
    pub fn cframe(x: f64, y: f64, z: f64) -> CFrame;

    #[luau(global = "CFrame.lookAt")]
    pub fn cframe_look_at(at: Vector3, look_at: Vector3) -> CFrame;

    #[luau(global = "Color3.fromRGB")]
    pub fn color3_rgb(r: i32, g: i32, b: i32) -> Color3;

    #[luau(global = "Instance.new")]
    pub fn instance_new(class_name: String) -> Instance;

    #[luau(global = "task.wait")]
    pub fn task_wait(seconds: f64) -> f64;

    #[luau(global = "task.defer")]
    pub fn task_defer(f: fn());

    #[luau(global = "os.clock")]
    pub fn os_clock() -> f64;

    #[luau(global = "workspace")]
    pub static workspace: Instance;
}
"#;
