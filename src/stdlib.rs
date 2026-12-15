/// Built-in Roblox Studio & Luau extern declarations loaded automatically when a file
/// writes `use roblox::*;` (or `use std::roblox::*;`).
///
/// Covers core Roblox math types, GUI classes, signals/connections, services, DataStore,
/// TweenService, RemoteEvent, and `task.*` scheduling with zero wrapper overhead.
pub const ROBLOX_PRELUDE_SRC: &str = r#"
extern "luau" {
    // ==================== MATH & DATA TYPES ====================

    pub type Vector2 {
        fn Dot(&self, other: Vector2) -> f64;
        fn Lerp(&self, goal: Vector2, alpha: f64) -> Vector2;
    }

    pub type Vector3 {
        fn Dot(&self, other: Vector3) -> f64;
        fn Cross(&self, other: Vector3) -> Vector3;
        fn Lerp(&self, goal: Vector3, alpha: f64) -> Vector3;
    }

    pub type CFrame {
        fn Lerp(&self, goal: CFrame, alpha: f64) -> CFrame;
        fn Inverse(&self) -> CFrame;
        fn ToWorldSpace(&self, cf: CFrame) -> CFrame;
        fn ToObjectSpace(&self, cf: CFrame) -> CFrame;
    }

    pub type Color3 {
        fn Lerp(&self, goal: Color3, alpha: f64) -> Color3;
        fn ToHex(&self) -> String;
    }

    pub type UDim {}

    pub type UDim2 {
        fn Lerp(&self, goal: UDim2, alpha: f64) -> UDim2;
    }

    pub type TweenInfo {}
    pub type EnumItem {}
    pub type Thread {}

    // ==================== EVENTS & CONNECTIONS ====================

    pub type RBXScriptConnection {
        fn Disconnect(&mut self);
    }

    pub type RBXScriptSignal {
        fn Connect(&self, callback: fn()) -> RBXScriptConnection;
        fn Once(&self, callback: fn()) -> RBXScriptConnection;
        fn Wait(&self);
    }

    // ==================== INSTANCES, PARTS & GUI ====================

    pub type Instance {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn FindFirstChildOfClass(&self, class_name: String) -> Option<Instance>;
        fn WaitForChild(&self, name: String) -> Instance;
        fn GetChildren(&self) -> Vec<Instance>;
        fn GetDescendants(&self) -> Vec<Instance>;
        fn IsA(&self, class_name: String) -> bool;
        fn Destroy(&mut self);
        fn Clone(&self) -> Instance;
        fn GetAttribute(&self, name: String) -> f64;
        fn SetAttribute(&mut self, name: String, value: f64);
    }

    pub type BasePart {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn Destroy(&mut self);
        fn Clone(&self) -> BasePart;
        fn GetAttribute(&self, name: String) -> f64;
        fn SetAttribute(&mut self, name: String, value: f64);
    }

    pub type ScreenGui {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn Destroy(&mut self);
    }

    pub type GuiObject {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn Destroy(&mut self);
        fn TweenPosition(&mut self, end_pos: UDim2);
        fn TweenSize(&mut self, end_size: UDim2);
    }

    pub type Frame {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn Destroy(&mut self);
        fn Clone(&self) -> Frame;
    }

    pub type TextLabel {
        fn Destroy(&mut self);
        fn Clone(&self) -> TextLabel;
    }

    pub type TextButton {
        fn Destroy(&mut self);
        fn Clone(&self) -> TextButton;
    }

    pub type ScrollingFrame {
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn Destroy(&mut self);
    }

    pub type Tween {
        fn Play(&mut self);
        fn Pause(&mut self);
        fn Cancel(&mut self);
    }

    // ==================== PLAYERS, REMOTES & SERVICES ====================

    pub type Player {
        fn Kick(&mut self, message: String);
        fn FindFirstChild(&self, name: String) -> Option<Instance>;
        fn WaitForChild(&self, name: String) -> Instance;
    }

    pub type Players {
        fn GetPlayers(&self) -> Vec<Player>;
        fn GetPlayerByUserId(&self, user_id: i64) -> Option<Player>;
    }

    pub type RemoteEvent {
        fn FireServer(&self, payload: String);
        fn FireClient(&self, player: Player, payload: String);
        fn FireAllClients(&self, payload: String);
    }

    pub type RunService {
        fn IsClient(&self) -> bool;
        fn IsServer(&self) -> bool;
        fn IsStudio(&self) -> bool;
    }

    pub type TweenService {
        fn Create(&self, target: Instance, info: TweenInfo, props: HashMap<String, f64>) -> Tween;
    }

    pub type UserInputService {
        fn IsKeyDown(&self, key_code: EnumItem) -> bool;
    }

    pub type CollectionService {
        fn GetTagged(&self, tag: String) -> Vec<Instance>;
        fn AddTag(&self, instance: Instance, tag: String);
        fn RemoveTag(&self, instance: Instance, tag: String);
        fn HasTag(&self, instance: Instance, tag: String) -> bool;
    }

    pub type DataStore {
        fn GetAsync(&self, key: String) -> Option<String>;
        fn SetAsync(&self, key: String, value: String);
        fn RemoveAsync(&self, key: String);
    }

    pub type DataStoreService {
        fn GetDataStore(&self, name: String) -> DataStore;
    }

    pub type HttpService {
        fn JSONEncode(&self, data: String) -> String;
        fn JSONDecode(&self, raw: String) -> String;
        fn GenerateGUID(&self, wrap_in_curly: bool) -> String;
    }

    pub type DataModel {
        fn GetService(&self, service_name: String) -> Instance;
    }

    // ==================== CONSTRUCTORS ====================

    #[luau(global = "Vector2.new")]
    pub fn vec2(x: f64, y: f64) -> Vector2;

    #[luau(global = "Vector3.new")]
    pub fn vec3(x: f64, y: f64, z: f64) -> Vector3;

    #[luau(global = "CFrame.new")]
    pub fn cframe(x: f64, y: f64, z: f64) -> CFrame;

    #[luau(global = "CFrame.lookAt")]
    pub fn cframe_look_at(at: Vector3, look_at: Vector3) -> CFrame;

    #[luau(global = "CFrame.Angles")]
    pub fn cframe_angles(rx: f64, ry: f64, rz: f64) -> CFrame;

    #[luau(global = "Color3.fromRGB")]
    pub fn color3_rgb(r: i32, g: i32, b: i32) -> Color3;

    #[luau(global = "Color3.fromHSV")]
    pub fn color3_hsv(h: f64, s: f64, v: f64) -> Color3;

    #[luau(global = "Color3.fromHex")]
    pub fn color3_hex(hex: String) -> Color3;

    #[luau(global = "UDim.new")]
    pub fn udim(scale: f64, offset: i32) -> UDim;

    #[luau(global = "UDim2.new")]
    pub fn udim2(x_scale: f64, x_offset: i32, y_scale: f64, y_offset: i32) -> UDim2;

    #[luau(global = "UDim2.fromScale")]
    pub fn udim2_scale(x: f64, y: f64) -> UDim2;

    #[luau(global = "UDim2.fromOffset")]
    pub fn udim2_offset(x: i32, y: i32) -> UDim2;

    #[luau(global = "TweenInfo.new")]
    pub fn tween_info(time: f64) -> TweenInfo;

    #[luau(global = "Instance.new")]
    pub fn instance_new(class_name: String) -> Instance;

    #[luau(global = "Instance.new")]
    pub fn frame_new(class_name: String) -> Frame;

    #[luau(global = "Instance.new")]
    pub fn text_label_new(class_name: String) -> TextLabel;

    #[luau(global = "Instance.new")]
    pub fn text_button_new(class_name: String) -> TextButton;

    // ==================== TASK SCHEDULER & GLOBALS ====================

    #[luau(global = "task.wait")]
    pub fn task_wait(seconds: f64) -> f64;

    #[luau(global = "task.spawn")]
    pub fn task_spawn(f: fn()) -> Thread;

    #[luau(global = "task.defer")]
    pub fn task_defer(f: fn()) -> Thread;

    #[luau(global = "task.delay")]
    pub fn task_delay(seconds: f64, f: fn()) -> Thread;

    #[luau(global = "task.cancel")]
    pub fn task_cancel(thread: Thread);

    #[luau(global = "os.clock")]
    pub fn os_clock() -> f64;

    #[luau(global = "workspace")]
    pub static workspace: Instance;

    #[luau(global = "game")]
    pub static game: DataModel;

    // Typed Roblox service getters (compile directly to `game:GetService("...")`!)
    #[luau(global = "game:GetService(\"Players\")")]
    pub static PLAYERS: Players;

    #[luau(global = "game:GetService(\"RunService\")")]
    pub static RUN_SERVICE: RunService;

    #[luau(global = "game:GetService(\"TweenService\")")]
    pub static TWEEN_SERVICE: TweenService;

    #[luau(global = "game:GetService(\"UserInputService\")")]
    pub static USER_INPUT_SERVICE: UserInputService;

    #[luau(global = "game:GetService(\"CollectionService\")")]
    pub static COLLECTION_SERVICE: CollectionService;

    #[luau(global = "game:GetService(\"DataStoreService\")")]
    pub static DATASTORE_SERVICE: DataStoreService;

    #[luau(global = "game:GetService(\"HttpService\")")]
    pub static HTTP_SERVICE: HttpService;

    #[luau(global = "game:GetService(\"ReplicatedStorage\")")]
    pub static REPLICATED_STORAGE: Instance;
}
"#;
