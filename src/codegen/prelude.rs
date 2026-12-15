/// Fine-grained tree-shaken prelude flags so generated Luau NEVER includes unused helpers
/// (ensuring 0 errors AND 0 `FunctionUnused` warnings under `luau-analyze`).
#[derive(Default)]
pub(crate) struct PreludeFlags {
    pub option_type: bool,
    pub option_none: bool,
    pub option_some: bool,
    pub result_type: bool,
    pub result_ok: bool,
    pub result_err: bool,
    pub bufvec_type: bool,
    pub bufvec_new: bool,
    pub bufvec_grow: bool,
    pub bufvec_push_struct: bool,
    pub bufvec_get_struct: bool,
    pub to_str: bool,
    pub clone: bool,
    pub eq: bool,
    pub vec_reverse: bool,
    pub vec_swap_remove: bool,
    pub str_trim: bool,
    pub str_starts_with: bool,
    pub str_ends_with: bool,
    pub str_parse: bool,
    pub pcall: bool,
    pub async_type: bool,
    pub async_spawn: bool,
    pub async_await: bool,
}

impl PreludeFlags {
    pub fn render(&self) -> String {
        let mut p = String::new();

        if self.option_type || self.option_none || self.option_some {
            p.push_str("export type Option<T> = { _tag: \"Some\", _0: T } | { _tag: \"None\" }\n");
        }
        if self.option_none {
            p.push_str("local _NONE: { _tag: \"None\" } = { _tag = \"None\" :: \"None\" }\n");
        }
        if self.option_some {
            p.push_str("local function _Some<T>(v: T): { _tag: \"Some\", _0: T }\n\treturn { _tag = \"Some\" :: \"Some\", _0 = v }\nend\n");
        }
        if self.option_type || self.option_none || self.option_some {
            p.push('\n');
        }

        let need_result_type =
            self.result_type || self.result_ok || self.result_err || self.str_parse || self.pcall;
        let need_ok = self.result_ok || self.str_parse || self.pcall;
        let need_err = self.result_err || self.str_parse || self.pcall;
        if need_result_type {
            p.push_str("export type Result<T, E> = { _tag: \"Ok\", _0: T } | { _tag: \"Err\", _0: E }\n");
        }
        if need_ok {
            p.push_str("local function _Ok<T>(v: T): { _tag: \"Ok\", _0: T }\n\treturn { _tag = \"Ok\" :: \"Ok\", _0 = v }\nend\n");
        }
        if need_err {
            p.push_str("local function _Err<E>(e: E): { _tag: \"Err\", _0: E }\n\treturn { _tag = \"Err\" :: \"Err\", _0 = e }\nend\n");
        }
        if need_result_type {
            p.push('\n');
        }

        let need_bv_type = self.bufvec_type
            || self.bufvec_new
            || self.bufvec_grow
            || self.bufvec_push_struct
            || self.bufvec_get_struct;
        let need_bv_grow = self.bufvec_grow || self.bufvec_push_struct;
        if need_bv_type {
            p.push_str("export type BufferVec = { buf: buffer, len: number, cap: number, stride: number }\n");
        }
        if self.bufvec_new {
            p.push_str("local function _rs_bufvec_new(stride: number, cap: number): BufferVec\n");
            p.push_str("\tlocal c = if cap > 0 then cap else 16\n");
            p.push_str("\treturn { buf = buffer.create(c * stride), len = 0, cap = c, stride = stride }\n");
            p.push_str("end\n");
        }
        if need_bv_grow {
            p.push_str("local function _rs_bufvec_grow(bv: BufferVec)\n");
            p.push_str("\tlocal newCap = bv.cap * 2\n");
            p.push_str("\tlocal newBuf = buffer.create(newCap * bv.stride)\n");
            p.push_str("\tbuffer.copy(newBuf, 0, bv.buf, 0, bv.len * bv.stride)\n");
            p.push_str("\tbv.buf = newBuf\n");
            p.push_str("\tbv.cap = newCap\n");
            p.push_str("end\n");
        }
        if self.bufvec_push_struct {
            p.push_str("local function _rs_bufvec_push_struct(bv: BufferVec, item: buffer)\n");
            p.push_str("\tif bv.len >= bv.cap then _rs_bufvec_grow(bv) end\n");
            p.push_str("\tbuffer.copy(bv.buf, bv.len * bv.stride, item, 0, bv.stride)\n");
            p.push_str("\tbv.len += 1\n");
            p.push_str("end\n");
        }
        if self.bufvec_get_struct {
            p.push_str("local function _rs_bufvec_get_struct(bv: BufferVec, idx: number): buffer\n");
            p.push_str("\tlocal out = buffer.create(bv.stride)\n");
            p.push_str("\tbuffer.copy(out, 0, bv.buf, idx * bv.stride, bv.stride)\n");
            p.push_str("\treturn out\n");
            p.push_str("end\n");
        }
        if need_bv_type {
            p.push('\n');
        }

        if self.to_str {
            p.push_str("local function _rs_to_str(v: any): string\n");
            p.push_str("\tif type(v) == \"table\" then\n");
            p.push_str("\t\tif v._tag == \"Some\" then return \"Some(\" .. _rs_to_str(v._0) .. \")\" end\n");
            p.push_str("\t\tif v._tag == \"None\" then return \"None\" end\n");
            p.push_str("\t\tif v._tag == \"Ok\" then return \"Ok(\" .. _rs_to_str(v._0) .. \")\" end\n");
            p.push_str("\t\tif v._tag == \"Err\" then return \"Err(\" .. _rs_to_str(v._0) .. \")\" end\n");
            p.push_str("\t\tlocal parts: { string } = {}\n");
            p.push_str("\t\tif #v > 0 then\n");
            p.push_str("\t\t\tfor i = 1, #v do table.insert(parts, _rs_to_str(v[i])) end\n");
            p.push_str("\t\t\treturn \"[\" .. table.concat(parts, \", \") .. \"]\"\n");
            p.push_str("\t\tend\n");
            p.push_str("\t\tfor k, val in v do table.insert(parts, tostring(k) .. \": \" .. _rs_to_str(val)) end\n");
            p.push_str("\t\treturn \"{ \" .. table.concat(parts, \", \") .. \" }\"\n");
            p.push_str("\tend\n");
            p.push_str("\treturn tostring(v)\n");
            p.push_str("end\n\n");
        }

        if self.clone {
            p.push_str("local function _rs_clone<T>(v: T): T\n");
            p.push_str("\tif type(v) == \"buffer\" then\n");
            p.push_str("\t\tlocal b = buffer.create(buffer.len(v :: any))\n");
            p.push_str("\t\tbuffer.copy(b, 0, v :: any, 0)\n");
            p.push_str("\t\treturn b :: any\n");
            p.push_str("\telseif type(v) == \"table\" then\n");
            p.push_str("\t\tlocal out = table.clone(v :: any)\n");
            p.push_str("\t\tfor k, val in out do\n");
            p.push_str("\t\t\tif type(val) == \"table\" or type(val) == \"buffer\" then\n");
            p.push_str("\t\t\t\tout[k] = _rs_clone(val)\n");
            p.push_str("\t\t\tend\n");
            p.push_str("\t\tend\n");
            p.push_str("\t\treturn out :: any\n");
            p.push_str("\tend\n");
            p.push_str("\treturn (v :: any) :: T\n");
            p.push_str("end\n\n");
        }

        if self.eq {
            p.push_str("local function _rs_eq(a: any, b: any): boolean\n");
            p.push_str("\tif a == b then return true end\n");
            p.push_str("\tif type(a) ~= type(b) then return false end\n");
            p.push_str("\tif type(a) == \"table\" then\n");
            p.push_str("\t\tfor k, v in a do if not _rs_eq(v, b[k]) then return false end end\n");
            p.push_str("\t\tfor k in b do if a[k] == nil then return false end end\n");
            p.push_str("\t\treturn true\n");
            p.push_str("\tend\n");
            p.push_str("\treturn false\n");
            p.push_str("end\n\n");
        }

        if self.vec_reverse {
            p.push_str("local function _rs_vec_reverse<T>(v: { T })\n");
            p.push_str("\tlocal i, j = 1, #v\n");
            p.push_str("\twhile i < j do v[i], v[j] = v[j], v[i]; i += 1; j -= 1 end\n");
            p.push_str("end\n\n");
        }
        if self.vec_swap_remove {
            p.push_str("local function _rs_vec_swap_remove<T>(v: { T }, idx: number): T\n");
            p.push_str("\tlocal n = #v\n");
            p.push_str("\tlocal val = v[idx + 1]\n");
            p.push_str("\tv[idx + 1] = v[n]\n");
            p.push_str("\tv[n] = nil :: any\n");
            p.push_str("\treturn val\n");
            p.push_str("end\n\n");
        }

        if self.str_trim {
            p.push_str("local function _rs_str_trim(s: string): string\n");
            p.push_str("\treturn (string.gsub(s, \"^%s*(.-)%s*$\", \"%1\"))\n");
            p.push_str("end\n\n");
        }
        if self.str_starts_with {
            p.push_str("local function _rs_str_starts_with(s: string, prefix: string): boolean\n");
            p.push_str("\treturn string.sub(s, 1, #prefix) == prefix\n");
            p.push_str("end\n\n");
        }
        if self.str_ends_with {
            p.push_str("local function _rs_str_ends_with(s: string, suffix: string): boolean\n");
            p.push_str("\treturn suffix == \"\" or string.sub(s, -#suffix) == suffix\n");
            p.push_str("end\n\n");
        }
        if self.str_parse {
            p.push_str("local function _rs_str_parse(s: string): Result<number, string>\n");
            p.push_str("\tlocal n = tonumber(s)\n");
            p.push_str("\tif n ~= nil then return _Ok(n) end\n");
            p.push_str("\treturn _Err(\"failed to parse '\" .. s .. \"' as number\")\n");
            p.push_str("end\n\n");
        }
        if self.pcall {
            p.push_str("local function _rs_pcall<T>(fn: () -> T): Result<T, string>\n");
            p.push_str("\tlocal ok, res = pcall(fn)\n");
            p.push_str("\tif ok then return _Ok(res) end\n");
            p.push_str("\treturn _Err(tostring(res))\n");
            p.push_str("end\n\n");
        }
        if self.async_type || self.async_spawn || self.async_await {
            p.push_str("export type TaskHandle<T> = { done: boolean, ok: boolean, value: T, err: any, waiters: { thread } }\n");
        }
        if self.async_spawn {
            p.push_str("local function _rs_spawn<T>(fn: () -> T): TaskHandle<T>\n");
            p.push_str("\tlocal handle: TaskHandle<T> = { done = false, ok = false, value = nil :: any, err = nil, waiters = {} }\n");
            p.push_str("\tlocal function runner()\n");
            p.push_str("\t\tlocal ok, res = pcall(fn)\n");
            p.push_str("\t\thandle.ok = ok\n");
            p.push_str("\t\tif ok then handle.value = res else handle.err = res end\n");
            p.push_str("\t\thandle.done = true\n");
            p.push_str("\t\tfor _, w in handle.waiters do\n");
            p.push_str("\t\t\tcoroutine.resume(w)\n");
            p.push_str("\t\tend\n");
            p.push_str("\tend\n");
            p.push_str("\tlocal co = coroutine.create(runner)\n");
            p.push_str("\tcoroutine.resume(co)\n");
            p.push_str("\treturn handle\n");
            p.push_str("end\n");
        }
        if self.async_await {
            p.push_str("local function _rs_await<T>(handle: TaskHandle<T>): T\n");
            p.push_str("\tif not handle.done then\n");
            p.push_str("\t\ttable.insert(handle.waiters, coroutine.running())\n");
            p.push_str("\t\tcoroutine.yield()\n");
            p.push_str("\tend\n");
            p.push_str("\tif not handle.ok then error(handle.err) end\n");
            p.push_str("\treturn handle.value\n");
            p.push_str("end\n");
        }
        if self.async_type || self.async_spawn || self.async_await {
            p.push('\n');
        }

        p
    }
}
