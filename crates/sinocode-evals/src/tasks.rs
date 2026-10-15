// =============================================================================
// sinocode-evals - 内置离线任务集
// =============================================================================
// 全部确定性、零网络：ScriptedProvider 预置每轮响应，真实 AgentLoop 执行真实
// 文件工具。新增任务只需在此追加 EvalCase。
// =============================================================================

use crate::case::{EvalCase, Expectations, FileExpectation, ScriptedToolCall, ScriptedTurn};
use serde_json::json;

/// 内置离线任务集（至少一个可运行任务；当前两个）
pub fn offline_suite() -> Vec<EvalCase> {
    vec![create_then_read_case(), tool_failure_recovery_case()]
}

/// 任务 1：创建文件 → 读取确认（单工具往返的双工具版本）
pub fn create_then_read_case() -> EvalCase {
    EvalCase {
        id: "fs-create-then-read".to_string(),
        description: "创建 hello.txt 并读回确认".to_string(),
        prompt: "请在当前工作目录创建文件 hello.txt，内容恰好为 hello evals 加一个换行，然后用 read_file 读回确认内容。".to_string(),
        fixture_files: vec![],
        turns: vec![
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-write-1".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/hello.txt",
                        "content": "hello evals\n"
                    }),
                }],
                prompt_tokens: 120,
                completion_tokens: 40,
            },
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-read-1".to_string(),
                    name: "read_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/hello.txt"
                    }),
                }],
                prompt_tokens: 130,
                completion_tokens: 30,
            },
            ScriptedTurn {
                text: "已完成：hello.txt 已创建，读回内容为 hello evals，与要求一致。".to_string(),
                tool_calls: vec![],
                prompt_tokens: 140,
                completion_tokens: 60,
            },
        ],
        expect: Expectations {
            expect_done: true,
            expect_error_contains: None,
            tool_sequence: vec!["write_file".to_string(), "read_file".to_string()],
            tool_failures: 0,
            files: vec![FileExpectation {
                path: "hello.txt".into(),
                exists: Some(true),
                content_contains: None,
                content_equals: Some("hello evals\n".to_string()),
            }],
            max_iterations: Some(3),
            min_total_tokens: Some(400),
        },
    }
}

/// 任务 2：工具失败恢复（读取不存在文件 → 收到错误 → 创建文件 → 正常结束）
pub fn tool_failure_recovery_case() -> EvalCase {
    EvalCase {
        id: "fs-tool-failure-recovery".to_string(),
        description: "首次读取不存在文件失败，随后创建并恢复任务".to_string(),
        prompt: "先读取工作目录中的 notes.txt；如果不存在就创建它，内容为 recovered 加换行。"
            .to_string(),
        fixture_files: vec![],
        turns: vec![
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-read-missing".to_string(),
                    name: "read_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/notes.txt"
                    }),
                }],
                prompt_tokens: 100,
                completion_tokens: 30,
            },
            ScriptedTurn {
                text: String::new(),
                tool_calls: vec![ScriptedToolCall {
                    id: "call-write-recover".to_string(),
                    name: "write_file".to_string(),
                    arguments: json!({
                        "file_path": "${WORKDIR}/notes.txt",
                        "content": "recovered\n"
                    }),
                }],
                prompt_tokens: 110,
                completion_tokens: 40,
            },
            ScriptedTurn {
                text: "notes.txt 原本不存在，已按错误反馈创建该文件，任务已完成。".to_string(),
                tool_calls: vec![],
                prompt_tokens: 120,
                completion_tokens: 50,
            },
        ],
        expect: Expectations {
            expect_done: true,
            expect_error_contains: None,
            tool_sequence: vec!["read_file".to_string(), "write_file".to_string()],
            tool_failures: 1,
            files: vec![FileExpectation {
                path: "notes.txt".into(),
                exists: Some(true),
                content_contains: None,
                content_equals: Some("recovered\n".to_string()),
            }],
            max_iterations: Some(3),
            min_total_tokens: Some(300),
        },
    }
}
