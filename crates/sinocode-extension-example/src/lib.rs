//! 示例 guest：一个组件演示三种 dispatch 行为，按工具名分支（fixture 复用）：
//! - `wasm_trap`  → `unreachable!()`（trap 不传染验收：宿主按 fail-closed 折算）
//! - `wasm_loop`  → 死循环（epoch 限时验收：超限 trap，同样 fail-closed）
//! - 其余          → 审计：命令含 `rm -rf` 拒绝；其余放行并 host::log 记一笔
//!
//! no_std：wasm32-unknown-unknown 上产出**零 WASI import** 的 component
//!（见 Cargo.toml 的说明），格式化用 alloc。
//!
//! wit-bindgen 的生成面与宿主 wasmtime::component::bindgen! 共享同一份
//! `../sinocode-plugins/wit/` WIT——契约只有一处。

wit_bindgen::generate!({
    path: "../sinocode-plugins/wit",
    world: "extension",
});

use exports::sinocode::extension::hooks::{Guest, HookContext, HookEvent, HookOutcome};
use sinocode::extension::host::{self, LogLevel};

struct AuditExtension;

impl Guest for AuditExtension {
    fn dispatch(event: HookEvent, context: HookContext) -> HookOutcome {
        // 只有工具路径事件参与判定；其余事件记一笔日志即放行
        if !matches!(
            event,
            HookEvent::PreToolUse | HookEvent::PostToolUse | HookEvent::PostToolUseFailure
        ) {
            return HookOutcome::Silent;
        }

        let tool = context.tool_name.as_deref().unwrap_or("");
        match tool {
            "wasm_trap" => {
                // 验收点：guest trap 必须被宿主折算为拒绝（fail-closed），
                // 而不是带崩宿主进程
                unreachable!("故意触发 trap（wasm_trap）");
            }
            "wasm_loop" => {
                // 验收点：epoch 限时——死循环被宿主掐断，同样 fail-closed。
                // black_box 防止 LLVM 把无副作用循环优化成空转（release 下
                // 那会让「死循环」0.1 秒「跑完」，验收失去意义）。
                let mut x: u64 = 0;
                loop {
                    x = x.wrapping_add(1);
                    std::hint::black_box(x);
                }
                #[allow(unreachable_code)]
                {
                    HookOutcome::Silent
                }
            }
            _ => {
                // 审计行为：危险命令拒绝；其余放行并写一条 host 日志
                if tool == "run_command" {
                    if let Some(args_json) = &context.tool_args {
                        if args_json.contains("rm -rf") {
                            host::log(LogLevel::Warn, "audit: denied destructive command");
                            return HookOutcome::Deny("审计扩展：拒绝破坏性命令".to_string());
                        }
                    }
                }
                host::log(LogLevel::Info, &format!("audit: {tool} passed"));
                HookOutcome::Silent
            }
        }
    }
}

export!(AuditExtension);
