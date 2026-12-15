#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

if command -v rsluau >/dev/null 2>&1; then
  BIN="$(command -v rsluau)"
else
  TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/cargo-target/RustInLuau}"
  CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --quiet --manifest-path "$ROOT_DIR/Cargo.toml"
  BIN="$TARGET_DIR/release/rsluau"
fi

WORK="${TMPDIR:-/tmp}/rsluau_bench_$$"
mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT

# ==============================================================================
# BENCHMARK 1: 20,000 Particles x 100 Physics Steps (2,000,000 updates)
# ==============================================================================

cat > "$WORK/ecs_rsluau.rsluau" <<'EOF'
#![safety(strict)]

extern "luau" {
    #[luau(global = "os.clock")]
    fn clock() -> f64;
    #[luau(global = "gcinfo")]
    fn mem_kb() -> f64;
}

#[packed]
#[derive(Copy, Clone)]
struct Particle {
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vy: f32,
    vz: f32,
    life: f32,
    active: u8,
}

fn main() {
    let n: usize = 20000;
    let t0 = clock();
    let mut particles: BufferVec<Particle> = BufferVec::with_capacity(n);
    for i in 0..n {
        let fi = i as f32;
        particles.push(Particle {
            x: fi * 0.01,
            y: 10.0,
            z: 0.0,
            vx: 1.5,
            vy: -0.5,
            vz: 0.25,
            life: 10.0,
            active: 1,
        });
    }
    let dt: f32 = 0.016;
    for _step in 0..100 {
        for i in 0..particles.len() {
            if particles[i].active == 1 {
                particles[i].x += particles[i].vx * dt;
                particles[i].y += particles[i].vy * dt;
                particles[i].z += particles[i].vz * dt;
                particles[i].life -= dt;
            }
        }
    }
    let dt_ms = (clock() - t0) * 1000.0;
    let kb = mem_kb();
    println!("rsluau -O2 #[packed]+hoist : {:>7.2} ms | heap ~{:.0} KB | checksum={:.3}", dt_ms, kb, particles[0].x + particles[19999].life);
}
EOF

cat > "$WORK/ecs_naive_luau.luau" <<'EOF'
--!optimize 2
local function main()
    local n = 20000
    local t0 = os.clock()
    local particles = table.create(n)
    for i = 1, n do
        local fi = (i - 1)
        particles[i] = { x = fi * 0.01, y = 10.0, z = 0.0, vx = 1.5, vy = -0.5, vz = 0.25, life = 10.0, active = 1 }
    end
    local dt = 0.016
    for _step = 1, 100 do
        for i = 1, #particles do
            local p = particles[i]
            if p.active == 1 then
                p.x += p.vx * dt
                p.y += p.vy * dt
                p.z += p.vz * dt
                p.life -= dt
            end
        end
    end
    print(string.format("Luau tables (VM)           : %7.2f ms | heap ~%.0f KB | checksum=%.3f", (os.clock() - t0) * 1000.0, gcinfo(), particles[1].x + particles[20000].life))
end
main()
EOF

cat > "$WORK/ecs_native_luau.luau" <<'EOF'
--!native
--!optimize 2
local function main()
    local n = 20000
    local t0 = os.clock()
    local particles = table.create(n)
    for i = 1, n do
        local fi = (i - 1)
        particles[i] = { x = fi * 0.01, y = 10.0, z = 0.0, vx = 1.5, vy = -0.5, vz = 0.25, life = 10.0, active = 1 }
    end
    local dt = 0.016
    for _step = 1, 100 do
        for i = 1, #particles do
            local p = particles[i]
            if p.active == 1 then
                p.x += p.vx * dt
                p.y += p.vy * dt
                p.z += p.vz * dt
                p.life -= dt
            end
        end
    end
    print(string.format("Luau tables (--!native)    : %7.2f ms | heap ~%.0f KB | checksum=%.3f", (os.clock() - t0) * 1000.0, gcinfo(), particles[1].x + particles[20000].life))
end
main()
EOF

# ==============================================================================
# BENCHMARK 2: Functional Pipeline (5 x 200,000 items: filter -> map -> sum)
# ==============================================================================

cat > "$WORK/iter_rsluau.rsluau" <<'EOF'
#![safety(strict)]

extern "luau" {
    #[luau(global = "os.clock")]
    fn clock() -> f64;
    #[luau(global = "gcinfo")]
    fn mem_kb() -> f64;
}

fn main() {
    let t0 = clock();
    let mut total: f64 = 0.0;
    for _round in 0..5 {
        let s: f64 = (1..=200000)
            .filter(|x| x % 2 == 0)
            .map(|x| (x as f64) * 0.25)
            .sum();
        total += s;
    }
    println!("rsluau -O2 fused iterator  : {:>7.2} ms | heap ~{:.0} KB | total={:.0}", (clock() - t0) * 1000.0, mem_kb(), total);
}
EOF

cat > "$WORK/iter_naive_luau.luau" <<'EOF'
--!native
--!optimize 2
local function filter(arr, pred)
    local out = {}
    for i = 1, #arr do
        if pred(arr[i]) then table.insert(out, arr[i]) end
    end
    return out
end
local function map(arr, fn)
    local out = table.create(#arr)
    for i = 1, #arr do out[i] = fn(arr[i]) end
    return out
end
local function sum(arr)
    local acc = 0
    for i = 1, #arr do acc += arr[i] end
    return acc
end
local function main()
    local t0 = os.clock()
    local total = 0
    for _round = 1, 5 do
        local range = table.create(200000)
        for i = 1, 200000 do range[i] = i end
        local evens = filter(range, function(x) return x % 2 == 0 end)
        local scaled = map(evens, function(x) return x * 0.25 end)
        total += sum(scaled)
    end
    print(string.format("Luau functional pipeline   : %7.2f ms | heap ~%.0f KB | total=%.0f", (os.clock() - t0) * 1000.0, gcinfo(), total))
end
main()
EOF

"$BIN" build "$WORK/ecs_rsluau.rsluau" -O2 -o "$WORK/ecs_rsluau.luau" --stats
"$BIN" build "$WORK/iter_rsluau.rsluau" -O2 -o "$WORK/iter_rsluau.luau" --stats

echo ""
echo "=== BENCHMARK 1: 20,000 Particles x 100 Physics Steps (2M updates) ==="
luau "$WORK/ecs_naive_luau.luau"
luau --codegen "$WORK/ecs_native_luau.luau"
luau --codegen "$WORK/ecs_rsluau.luau"

echo ""
echo "=== BENCHMARK 2: Functional Pipeline (5 x 200,000 items: filter -> map -> sum) ==="
luau --codegen "$WORK/iter_naive_luau.luau"
luau --codegen "$WORK/iter_rsluau.luau"
